use std::collections::BTreeMap;

use contract_llm::{
    Block, LlmError, LlmErrorKind, LlmEvent, LlmSink, ProtocolReply, StopReason, Usage,
};
use contract_session::ToolCallId;
use serde_json::{Map, Value, json};

/// Puts a stream together.
#[derive(Default)]
pub struct Reader {
    /// The blocks by `index`, and the JSON text of the input of a tool.
    blocks: BTreeMap<u64, (Value, String)>,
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
                self.blocks.insert(index, (block, String::new()));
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
            "message_delta" => {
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
        let blocks = std::mem::take(&mut self.blocks).into_values();
        Ok(ProtocolReply {
            content: blocks.filter_map(finished).collect(),
            stop,
            usage: self.usage(),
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
