use std::collections::BTreeMap;

use contract_llm::{
    Block, LlmError, LlmErrorKind, LlmEvent, LlmSink, ProtocolReply, SearchStatus, StopReason,
    Usage,
};
use contract_session::ToolCallId;
use serde_json::{Map, Value, json};

/// Puts a stream together.
#[derive(Default)]
pub struct Reader {
    /// The blocks by `index`, and the JSON text of the input of a tool.
    blocks: BTreeMap<u64, (Value, String)>,
    /// Only outstanding searches survive a pause_turn. Block indices restart at zero.
    queries: BTreeMap<String, String>,
    /// The block whose input or citations still need to be flushed.
    pending: Option<u64>,
    stop: Option<StopReason>,
    /// The last event has only the counts that changed.
    usage: Map<String, Value>,
    /// Readable thinking went to the sink already.
    has_thought: bool,
}

/// Between the thinking of two blocks.
const BLOCKS: &str = "\n\n";

impl Reader {
    /// Takes one event. Returns the reply when this was the last one.
    pub fn read(
        &mut self,
        event: &Value,
        sink: &LlmSink,
    ) -> Result<Option<ProtocolReply>, LlmError> {
        let index = event["index"].as_u64().unwrap_or(0);
        match event["type"].as_str().unwrap_or_default() {
            "message_start" => self.count(&event["message"]["usage"]),
            "content_block_start" => {
                self.end_block(sink)?;
                let block = event["content_block"].clone();
                if let Some(text) = block["text"].as_str().filter(|text| !text.is_empty()) {
                    sink.send(LlmEvent::Text(text.to_string()));
                }
                if block["type"] == "thinking" {
                    // The thinking of a reply is one text for the user.
                    if self.has_thought {
                        sink.send(LlmEvent::Reasoning(BLOCKS.to_string()));
                    }
                    self.think(block["thinking"].as_str().unwrap_or_default(), sink);
                }
                if is_search(&block)
                    && let Some(id) = block["id"].as_str()
                {
                    sink.send(LlmEvent::WebSearch {
                        id: id.to_owned(),
                        status: SearchStatus::Starting,
                        query: query(&block),
                    });
                } else if block["type"] == "web_search_tool_result"
                    && let Some(id) = block["tool_use_id"].as_str()
                {
                    sink.send(LlmEvent::WebSearch {
                        id: id.to_owned(),
                        status: if search_failed(&block) {
                            SearchStatus::Failed
                        } else {
                            SearchStatus::Completed
                        },
                        query: self.queries.remove(id),
                    });
                }
                self.blocks.insert(index, (block, String::new()));
                self.pending = Some(index);
            }
            "content_block_delta" => {
                if let Some((block, input)) = self.blocks.get_mut(&index) {
                    let delta = &event["delta"];
                    match delta["type"].as_str().unwrap_or_default() {
                        "text_delta" => {
                            add(block, delta, "text");
                            let text = delta["text"].as_str().unwrap_or_default();
                            sink.send(LlmEvent::Text(text.to_string()));
                        }
                        "input_json_delta" => {
                            input.push_str(delta["partial_json"].as_str().unwrap_or_default());
                        }
                        "citations_delta" => {
                            if !block["citations"].is_array() {
                                block["citations"] = json!([]);
                            }
                            if let Some(citations) = block["citations"].as_array_mut() {
                                citations.push(delta["citation"].clone());
                            }
                        }
                        "thinking_delta" => {
                            add(block, delta, "thinking");
                            let text = delta["thinking"].as_str().unwrap_or_default();
                            if !text.is_empty() {
                                self.has_thought = true;
                                sink.send(LlmEvent::Reasoning(text.to_string()));
                            }
                        }
                        "signature_delta" => add(block, delta, "signature"),
                        _ => {}
                    }
                }
            }
            "content_block_stop" => self.end_block(sink)?,
            "message_delta" => {
                self.end_block(sink)?;
                self.count(&event["usage"]);
                match event["delta"]["stop_reason"].as_str() {
                    None => {}
                    Some("end_turn" | "tool_use" | "stop_sequence") => {
                        self.stop = Some(StopReason::Done);
                    }
                    Some("max_tokens") => self.stop = Some(StopReason::MaxTokens),
                    Some(other) => self.stop = Some(StopReason::Other(other.to_string())),
                }
            }
            "message_stop" => return self.finish().map(Some),
            "error" => return Err(error(event)),
            _ => {}
        }
        Ok(None)
    }

    fn end_block(&mut self, sink: &LlmSink) -> Result<(), LlmError> {
        if let Some(index) = self.pending.take()
            && let Some((block, input)) = self.blocks.get_mut(&index)
        {
            if is_search(block) {
                if !input.is_empty() {
                    block["input"] = serde_json::from_str(input).map_err(|_| {
                        LlmError::new(LlmErrorKind::Temporary, "incomplete web search input")
                    })?;
                }
                if let Some(id) = block["id"].as_str() {
                    let query = query(block);
                    if let Some(text) = &query {
                        self.queries.insert(id.to_owned(), text.clone());
                    }
                    sink.send(LlmEvent::WebSearch {
                        id: id.to_owned(),
                        status: SearchStatus::Searching,
                        query,
                    });
                }
            }
            let links = sources(block);
            if !links.is_empty() {
                sink.send(LlmEvent::Text(links));
            }
        }
        Ok(())
    }

    fn think(&mut self, text: &str, sink: &LlmSink) {
        if !text.is_empty() {
            self.has_thought = true;
            sink.send(LlmEvent::Reasoning(text.to_string()));
        }
    }

    fn count(&mut self, usage: &Value) {
        for (name, value) in usage.as_object().into_iter().flatten() {
            if !value.is_null() {
                self.usage.insert(name.clone(), value.clone());
            }
        }
    }

    fn finish(&mut self) -> Result<ProtocolReply, LlmError> {
        let Some(stop) = self.stop.take() else {
            let message = "the stream ended before the reply was complete";
            return Err(LlmError::new(LlmErrorKind::Temporary, message));
        };
        let mut content = Vec::new();
        for (block, input) in std::mem::take(&mut self.blocks).into_values() {
            match block["type"].as_str() {
                _ if is_search(&block) => {
                    content.push(Block::web_search(block));
                }
                Some("web_search_tool_result") => {
                    let error = sources(&block);
                    content.push(Block::web_search(block));
                    if !error.is_empty() {
                        content.push(Block::Text {
                            text: error,
                            phase: None,
                        });
                    }
                }
                Some("text")
                    if block["citations"]
                        .as_array()
                        .is_some_and(|items| !items.is_empty()) =>
                {
                    let mut text = block["text"].as_str().unwrap_or_default().to_string();
                    text.push_str(&sources(&block));
                    content.push(Block::web_search(block));
                    content.push(Block::Text { text, phase: None });
                }
                _ => content.extend(finished((block, input))),
            }
        }
        let usage = self.usage();
        self.usage.clear();
        self.has_thought = false;
        Ok(ProtocolReply {
            content,
            stop,
            usage,
        })
    }

    fn usage(&self) -> Usage {
        let tokens = |name: &str| self.usage.get(name).and_then(Value::as_u64).unwrap_or(0);
        let cache_read = tokens("cache_read_input_tokens");
        let cache_write = tokens("cache_creation_input_tokens");
        Usage {
            // `input_tokens` is only the part that the cache has nothing to do with.
            input: tokens("input_tokens") + cache_read + cache_write,
            output: tokens("output_tokens"),
            cache_read,
            cache_write,
            cost: None,
        }
    }
}

fn is_search(block: &Value) -> bool {
    block["type"] == "server_tool_use" && block["name"] == "web_search"
}

fn query(block: &Value) -> Option<String> {
    block["input"]["query"].as_str().map(str::to_owned)
}

fn search_failed(block: &Value) -> bool {
    block["content"]["type"] == "web_search_tool_result_error"
}

fn sources(block: &Value) -> String {
    if block["type"] == "web_search_tool_result" && search_failed(block) {
        let code = block["content"]["error_code"].as_str().unwrap_or("unknown");
        return format!("\n\nWeb search failed ({code}).\n\n");
    }
    let mut links = String::new();
    for citation in block["citations"].as_array().into_iter().flatten() {
        if citation["type"] == "web_search_result_location"
            && let Some(url) = citation["url"].as_str()
            && let Some(link) =
                llm_http::citation(url, citation["title"].as_str().unwrap_or_default())
        {
            links.push(' ');
            links.push_str(&link);
        }
    }
    links
}

fn add(block: &mut Value, delta: &Value, field: &str) {
    let old = block[field].as_str().unwrap_or_default();
    let more = delta[field].as_str().unwrap_or_default();
    block[field] = json!(format!("{old}{more}"));
}

fn finished((block, input): (Value, String)) -> Option<Block> {
    let text = |name: &str| block[name].as_str().unwrap_or_default().to_string();
    match block["type"].as_str().unwrap_or_default() {
        "text" => Some(Block::Text {
            text: text("text"),
            phase: None,
        }),
        "tool_use" => Some(Block::ToolCall {
            id: ToolCallId(text("id")),
            name: text("name"),
            // Without a delta, the start had the whole input.
            arguments: match input.is_empty() {
                true => block["input"].to_string(),
                false => input,
            },
        }),
        "thinking" | "redacted_thinking" => Some(Block::Reasoning {
            summary: text("thinking"),
            data: block,
        }),
        kind => {
            tracing::warn!(kind, "the reply has a block of an unknown kind");
            None
        }
    }
}

/// An error in the middle of the stream. There is no status and no code, only a type.
fn error(event: &Value) -> LlmError {
    let mut error = llm_http::error(event);
    if let Some("overloaded_error" | "api_error" | "rate_limit_error" | "timeout_error") =
        event["error"]["type"].as_str()
    {
        error.kind = LlmErrorKind::Temporary;
    }
    error
}
