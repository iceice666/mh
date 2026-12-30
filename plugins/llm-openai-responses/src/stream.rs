use std::collections::BTreeMap;

use contract_llm::{Block, LlmError, LlmEvent, LlmSink, ProtocolReply, StopReason, Usage};
use contract_session::ToolCallId;
use llm_http::error;
use serde_json::Value;

/// Puts a stream together.
#[derive(Default)]
pub struct Reader {
    /// The finished items by `output_index`. Two items can be open at the same time, so
    /// they can finish in another order.
    items: BTreeMap<u64, Block>,
    /// Readable reasoning went to the sink already.
    has_reasoned: bool,
}

impl Reader {
    /// Takes one event. Returns the reply when this was the last one.
    pub fn read(
        &mut self,
        event: &Value,
        sink: &LlmSink,
    ) -> Result<Option<ProtocolReply>, LlmError> {
        let response = &event["response"];
        let stop = match event["type"].as_str().unwrap_or_default() {
            "response.output_text.delta" | "response.refusal.delta" => {
                if let Some(text) = event["delta"].as_str() {
                    sink.send(LlmEvent::Text(text.to_string()));
                }
                return Ok(None);
            }
            // A summary, or the reasoning itself from a model that shows it. A reply
            // can have many parts, and the item at the end joins them like this.
            "response.reasoning_summary_part.added" | "response.reasoning_text.added"
                if self.has_reasoned =>
            {
                sink.send(LlmEvent::Reasoning(PARTS.to_string()));
                return Ok(None);
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if let Some(text) = event["delta"].as_str().filter(|text| !text.is_empty()) {
                    self.has_reasoned = true;
                    sink.send(LlmEvent::Reasoning(text.to_string()));
                }
                return Ok(None);
            }
            "response.output_item.done" => {
                let index = event["output_index"].as_u64().unwrap_or(u64::MAX);
                if let Some(block) = block(&event["item"]) {
                    self.items.insert(index, block);
                }
                return Ok(None);
            }
            "response.completed" => StopReason::Done,
            "response.incomplete" => match response["incomplete_details"]["reason"].as_str() {
                Some("max_output_tokens") => StopReason::MaxTokens,
                reason => StopReason::Other(reason.unwrap_or("unknown").to_string()),
            },
            // The status was 200, but the request can still be refused.
            "error" => return Err(error(event)),
            "response.failed" => return Err(error(response)),
            _ => return Ok(None),
        };
        Ok(Some(ProtocolReply {
            content: std::mem::take(&mut self.items).into_values().collect(),
            stop,
            usage: usage(&response["usage"]),
        }))
    }
}

/// Between two parts of the readable reasoning.
const PARTS: &str = "\n\n";

/// The readable text of a reasoning item: its summary, or its content when the model
/// shows the reasoning itself.
fn summary(item: &Value) -> String {
    let texts = |field: &str| -> Vec<&str> {
        let parts = item[field].as_array().into_iter().flatten();
        let texts = parts.filter_map(|part| part["text"].as_str());
        texts.filter(|text| !text.is_empty()).collect()
    };
    let summary = texts("summary");
    match summary.is_empty() {
        true => texts("content").join(PARTS),
        false => summary.join(PARTS),
    }
}

fn block(item: &Value) -> Option<Block> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    match item["type"].as_str()? {
        "message" => {
            let parts = item["content"].as_array().into_iter().flatten();
            let part = |part: &Value| match part["type"].as_str() {
                Some("refusal") => text(&part["refusal"]),
                _ => text(&part["text"]),
            };
            Some(Block::Text {
                text: parts.map(part).collect(),
                phase: item["phase"].as_str().map(str::to_string),
            })
        }
        "function_call" => Some(Block::ToolCall {
            id: ToolCallId(text(&item["call_id"])),
            name: text(&item["name"]),
            arguments: text(&item["arguments"]),
        }),
        "reasoning" => Some(Block::Reasoning {
            data: item.clone(),
            summary: summary(item),
        }),
        kind => {
            tracing::warn!(kind, "the reply has an item of an unknown kind");
            None
        }
    }
}

fn usage(usage: &Value) -> Usage {
    let tokens = |value: &Value| value.as_u64().unwrap_or(0);
    let details = &usage["input_tokens_details"];
    Usage {
        input: tokens(&usage["input_tokens"]),
        output: tokens(&usage["output_tokens"]),
        cache_read: tokens(&details["cached_tokens"]),
        cache_write: tokens(&details["cache_write_tokens"]),
        cost: None,
    }
}
