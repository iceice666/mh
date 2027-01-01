//! The tools-only subset of MCP 2025-06-18. Exactly one request outstanding.
use std::collections::HashSet;

use anyhow::{Result, bail, ensure};
use contract_tools::ToolOutput;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout};

const VERSION: &str = "2025-06-18";
const FRAME: usize = 1024 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tool {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub input_schema: Value,
}

pub struct Connection {
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    line: Vec<u8>,
    id: u64,
    cancellable: bool,
}

enum Response {
    Result(Value),
    Error(String),
}

impl Response {
    fn success(self) -> Result<Value> {
        match self {
            Self::Result(value) => Ok(value),
            Self::Error(_) => bail!("MCP discovery request rejected"),
        }
    }
}

impl Connection {
    pub fn new(input: ChildStdin, output: ChildStdout) -> Self {
        Self {
            input,
            output: BufReader::new(output),
            line: Vec::new(),
            id: 0,
            cancellable: false,
        }
    }

    async fn send(&mut self, message: Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&message)?;
        ensure!(bytes.len() < FRAME, "MCP request too large");
        bytes.push(b'\n');
        // If interrupted mid-write the stream cannot carry another frame.
        let pending = std::mem::take(&mut self.cancellable);
        self.input.write_all(&bytes).await?;
        self.input.flush().await?;
        self.cancellable = pending;
        Ok(())
    }

    pub async fn cancel(&mut self) -> Result<()> {
        if self.cancellable {
            self.send(json!({
                "jsonrpc": "2.0", "method": "notifications/cancelled",
                "params": {"requestId": self.id}
            }))
            .await?;
        }
        Ok(())
    }

    // Keep partial input across a cancelled idle read. Never allocate an unbounded
    // String waiting for a newline from a broken process.
    pub async fn read(&mut self) -> Result<Value> {
        let remaining = FRAME - self.line.len();
        (&mut self.output)
            .take(remaining as u64)
            .read_until(b'\n', &mut self.line)
            .await?;
        ensure!(
            self.line.last() == Some(&b'\n'),
            "MCP stream closed or frame too long"
        );
        let frame: Value =
            serde_json::from_slice(&self.line).map_err(|_| anyhow::anyhow!("invalid MCP JSON"))?;
        self.line.clear();
        ensure!(frame["jsonrpc"] == "2.0", "expected JSON-RPC 2.0");
        Ok(frame)
    }

    pub async fn unsolicited(&mut self, frame: Value) -> Result<()> {
        ensure!(
            frame["method"].is_string()
                && frame.get("result").is_none()
                && frame.get("error").is_none()
                && frame.get("params").is_none_or(Value::is_object),
            "invalid MCP request or notification"
        );
        let Some(id) = frame.get("id") else {
            return Ok(());
        };
        ensure!(
            id.is_string() || id.is_i64() || id.is_u64(),
            "invalid MCP request id"
        );
        let reply = if frame["method"] == "ping" {
            json!({"jsonrpc":"2.0","id":id,"result":{}})
        } else {
            json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}})
        };
        self.send(reply).await
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Response> {
        self.id += 1;
        self.send(json!({"jsonrpc":"2.0","method":method,"params":params,"id":self.id}))
            .await?;
        self.cancellable = method != "initialize";
        loop {
            let mut frame = self.read().await?;
            if frame.get("method").is_some() {
                self.unsolicited(frame).await?;
                continue;
            }
            ensure!(
                frame["id"].as_u64() == Some(self.id),
                "unexpected MCP response id"
            );
            self.cancellable = false;
            if let Some(error) = frame.get("error") {
                ensure!(
                    frame.get("result").is_none()
                        && error["code"].is_i64()
                        && error["message"].is_string(),
                    "invalid MCP error"
                );
                return Ok(Response::Error(format!(
                    "MCP error {}: {}",
                    error["code"],
                    error["message"].as_str().unwrap()
                )));
            }
            ensure!(frame["result"].is_object(), "invalid MCP response");
            return Ok(Response::Result(frame["result"].take()));
        }
    }

    pub async fn discover(&mut self, server: &str) -> Result<Vec<Tool>> {
        let init = self
            .request(
                "initialize",
                json!({
                    "protocolVersion":VERSION,"capabilities":{},
                    "clientInfo":{"name":"mh","version":env!("CARGO_PKG_VERSION")}
                }),
            )
            .await?
            .success()?;
        ensure!(
            init["protocolVersion"] == VERSION
                && init["capabilities"]["tools"].is_object()
                && init["serverInfo"]["name"].is_string()
                && init["serverInfo"]["version"].is_string(),
            "unsupported MCP handshake"
        );
        self.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await?;
        let mut tools = Vec::new();
        let mut names = HashSet::new();
        let mut cursors = HashSet::new();
        let mut params = json!({});
        let mut size = 0;
        for _ in 0..32 {
            let mut page = self.request("tools/list", params).await?.success()?;
            size += serde_json::to_vec(&page)?.len();
            ensure!(size <= FRAME, "MCP catalog too large");
            let items = page
                .get_mut("tools")
                .and_then(Value::as_array_mut)
                .ok_or_else(|| anyhow::anyhow!("missing MCP tools"))?;
            ensure!(items.len() + names.len() <= 128, "too many MCP tools");
            for item in items {
                let tool: Tool = serde_json::from_value(item.take())
                    .map_err(|_| anyhow::anyhow!("invalid MCP tool"))?;
                ensure!(
                    tool.input_schema["type"] == "object"
                        && tool
                            .input_schema
                            .get("properties")
                            .is_none_or(Value::is_object)
                        && tool.input_schema.get("required").is_none_or(|v| v
                            .as_array()
                            .is_some_and(|a| a.iter().all(Value::is_string))),
                    "invalid MCP input schema"
                );
                ensure!(
                    !tool.name.is_empty() && names.insert(tool.name.clone()),
                    "missing or duplicate MCP tool name"
                );
                // Never normalize distinct names onto the same permission rule.
                if tool.name.len() + server.len() + 7 <= 64
                    && tool
                        .name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                {
                    tools.push(tool);
                } else {
                    tracing::warn!(server, "skipping non-portable MCP tool name");
                }
            }
            let Some(cursor) = page.get("nextCursor") else {
                return Ok(tools);
            };
            ensure!(
                cursor.is_string() && cursors.insert(cursor.clone()),
                "invalid or repeated MCP cursor"
            );
            params = json!({"cursor":cursor});
        }
        bail!("too many MCP pages")
    }

    pub async fn call(&mut self, name: String, arguments: Value) -> Result<ToolOutput> {
        let response = self
            .request("tools/call", json!({"name":name,"arguments":arguments}))
            .await?;
        match response {
            Response::Error(message) => Ok(ToolOutput::error(message)),
            Response::Result(value) => render(value),
        }
    }
}

fn render(result: Value) -> Result<ToolOutput> {
    let Some(content) = result["content"].as_array() else {
        bail!("missing MCP content")
    };
    ensure!(
        result.get("isError").is_none_or(Value::is_boolean),
        "invalid MCP isError"
    );
    let mut parts = Vec::new();
    for block in content {
        match block["type"].as_str() {
            Some("text") if block["text"].is_string() => {
                parts.push(block["text"].as_str().unwrap().to_owned())
            }
            Some("audio" | "image")
                if block["data"].is_string() && block["mimeType"].is_string() =>
            {
                parts.push("[MCP media omitted]".into())
            }
            Some("resource_link") if block["uri"].is_string() => parts.push(block.to_string()),
            Some("resource") if block["resource"].is_object() => {
                parts.push(block["resource"].to_string())
            }
            _ => bail!("invalid MCP content"),
        }
    }
    if let Some(value) = result.get("structuredContent") {
        ensure!(value.is_object(), "invalid structured MCP content");
        parts.push(value.to_string());
    }
    let text = parts.join("\n");
    Ok(if result["isError"] == true {
        ToolOutput::error(text)
    } else {
        ToolOutput::ok(text)
    })
}
