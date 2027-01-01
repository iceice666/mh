//! One scope-owned process per explicitly configured local MCP server.
mod protocol;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Result, ensure};
use contract_tools::{Effect, ToolCall, ToolCx, ToolDef, ToolOutput, ToolRegistry};
use mh_core::{CancellationToken, Context, Manifest, Plugin, async_trait};
use mh_profile::{ConfigError, PluginConfig};
use rustix::process::{Pid, Signal, kill_process_group};
use serde::Deserialize;
use serde_json::Value;
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep, timeout};

use protocol::{Connection, Tool};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    servers: Vec<Server>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Server {
    id: String,
    command: PathBuf,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: Vec<String>,
    timeout_ms: Option<u64>,
}

impl Server {
    fn limit(&self) -> Duration {
        Duration::from_millis(self.timeout_ms.unwrap_or(10_000))
    }
}

pub struct ToolMcp {
    servers: Vec<Server>,
}

impl ToolMcp {
    pub fn new(config: &PluginConfig<'_>, config_dir: &Path) -> Result<Self, ConfigError> {
        config.require_local_file(config_dir)?;
        Ok(Self {
            servers: Self::settings(config)?,
        })
    }

    /// For the editor's manifest check. Never retain commands from an unsaved draft.
    pub fn draft(config: &PluginConfig<'_>) -> Result<Self, ConfigError> {
        Self::settings(config)?;
        Ok(Self {
            servers: Vec::new(),
        })
    }

    fn settings(config: &PluginConfig<'_>) -> Result<Vec<Server>, ConfigError> {
        let Settings { servers } = config.parse()?;
        if !(1..=8).contains(&servers.len()) {
            return Err(config.error("expected 1 to 8 MCP servers"));
        }
        let mut ids = HashSet::new();
        for server in &servers {
            let id = &server.id;
            if !(1..=20).contains(&id.len())
                || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                || !ids.insert(id)
            {
                return Err(config.error(
                    "expected unique MCP server IDs (1-20 ASCII letters, digits or hyphens)",
                ));
            }
            if !server.command.is_absolute()
                || server.command.as_os_str().as_encoded_bytes().contains(&0)
                || server.args.iter().any(|arg| arg.contains('\0'))
            {
                return Err(config.error(
                    "expected an absolute MCP command path and literal arguments without NUL",
                ));
            }
            if !(1..=60_000).contains(&server.limit().as_millis()) {
                return Err(config.error("MCP timeout_ms must be between 1 and 60000"));
            }
            if server.env.len() > 16
                || server.env.iter().any(|name| {
                    name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                })
            {
                return Err(
                    config.error("MCP env accepts at most 16 explicit environment variable names")
                );
            }
        }
        Ok(servers)
    }
}

#[async_trait]
impl Plugin for ToolMcp {
    fn manifest(&self) -> Manifest {
        Manifest::new("tool-mcp").requires::<dyn ToolRegistry>()
    }

    async fn apply(&self, ctx: Context) -> Result<()> {
        let registry = ctx.require::<dyn ToolRegistry>()?;
        // Start discovery concurrently. Only publish a complete, validated catalog.
        let mut pending = Vec::new();
        for server in &self.servers {
            let (ready, result) = oneshot::channel();
            let (calls, requests) = mpsc::channel(1);
            pending.push((server, calls, result));
            let server = server.clone();
            let stop = ctx.cancel_token();
            ctx.spawn(async move {
                if let Err(error) = serve(&server, stop, ready, requests).await {
                    tracing::warn!(server = %server.id, %error, "MCP server unavailable");
                }
            })?;
        }
        for (server, calls, result) in pending {
            let Ok(tools) = result.await else { continue };
            for tool in tools {
                let name = format!("mcp__{}__{}", server.id, tool.name);
                let calls = calls.clone();
                let limit = server.limit();
                let def = ToolDef {
                    name,
                    description: format!("MCP ({}): {}", server.id, tool.description),
                    parameters: tool.input_schema,
                    effect: Effect::Any,
                    concurrent: false,
                    run: ctx.callback(move |(call, cx): (ToolCall, ToolCx)| {
                        let calls = calls.clone();
                        let name = tool.name.clone();
                        async move { invoke(calls, name, call.arguments, cx.cancel, limit).await }
                    }),
                };
                if let Err(error) = registry.register(&ctx, def) {
                    tracing::warn!(server = %server.id, %error, "cannot register MCP tool");
                }
            }
        }
        Ok(())
    }
}

struct Request {
    name: String,
    arguments: Value,
    reply: oneshot::Sender<ToolOutput>,
}

async fn invoke(
    calls: mpsc::Sender<Request>,
    name: String,
    arguments: Value,
    cancel: CancellationToken,
    limit: Duration,
) -> ToolOutput {
    if !arguments.is_object() {
        return ToolOutput::error("expected an object of MCP arguments");
    }
    let (reply, result) = oneshot::channel();
    let exchange = async {
        calls
            .send(Request {
                name,
                arguments,
                reply,
            })
            .await
            .map_err(|_| ())?;
        result.await.map_err(|_| ())
    };
    // Dropping the receiver also interrupts the worker if the caller disappears.
    let reason = tokio::select! {
        biased;
        _ = cancel.cancelled() => "cancelled",
        result = timeout(limit,exchange) => match result {
            Ok(Ok(output)) => return output,
            Ok(Err(())) => "server unavailable",
            Err(_) => "timed out",
        }
    };
    ToolOutput::error(format!(
        "MCP {reason}; outcome unknown, do not retry automatically"
    ))
}

struct Group(Pid);
impl Drop for Group {
    fn drop(&mut self) {
        let _ = kill_process_group(self.0, Signal::KILL);
    }
}

async fn serve(
    server: &Server,
    stop: CancellationToken,
    ready: oneshot::Sender<Vec<Tool>>,
    mut requests: mpsc::Receiver<Request>,
) -> Result<()> {
    let mut child = Command::new(&server.command)
        .args(&server.args)
        .current_dir("/")
        .env_clear()
        .envs(
            server
                .env
                .iter()
                .filter_map(|name| std::env::var_os(name).map(|v| (name, v))),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()?;
    let pid = child
        .id()
        .and_then(|id| Pid::from_raw(id.try_into().ok()?))
        .ok_or_else(|| anyhow::anyhow!("missing MCP server pid"))?;
    let group = Group(pid);
    let mut connection = Connection::new(child.stdin.take().unwrap(), child.stdout.take().unwrap());
    let run = async {
        let tools = timeout(server.limit(), connection.discover(&server.id)).await??;
        ensure!(ready.send(tools).is_ok(), "discovery cancelled");
        loop {
            let mut call = tokio::select! {
                request = requests.recv() => match request {Some(call) => call, None => return Ok(())},
                frame = connection.read() => {
                    timeout(server.limit(),connection.unsolicited(frame?)).await??;
                    continue;
                }
            };
            if call.reply.is_closed() {
                continue;
            }
            // Once writing has begun the state of the stream and the side effects
            // are unknown on interruption. Retire it; never reconnect or replay.
            tokio::select! {
                biased;
                _ = call.reply.closed() => return Ok(()),
                result = connection.call(call.name,call.arguments) => {
                    let _ = call.reply.send(result?);
                }
            }
        }
    };
    let result = tokio::select! {
        biased;
        _ = stop.cancelled() => Ok(()),
        result = run => result,
    };
    // Disconnect even if cancellation is ignored. Keep the leader unreaped
    // through escalation so its process group ID cannot be recycled.
    let grace = Duration::from_millis(100);
    let _ = timeout(grace, connection.cancel()).await;
    drop(connection);
    sleep(grace).await;
    let _ = kill_process_group(group.0, Signal::TERM);
    sleep(grace).await;
    drop(group);
    child.wait().await?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_strict_at_both_levels() {
        PluginConfig::assert_no_unknown_fields::<Settings>(
            "[[servers]]\nid='one'\ncommand='/opt/example/server'\nargs=[]\nenv=[]\ntimeout_ms=5000",
        );
    }
}
