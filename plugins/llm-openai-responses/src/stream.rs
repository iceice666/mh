use std::collections::BTreeMap;

use contract_llm::{
    Block, LlmError, LlmErrorKind, LlmEvent, LlmSink, ProtocolReply, StopReason, Usage,
};
use contract_session::ToolCallId;
use serde_json::Value;

/// Puts a stream together.
#[derive(Default)]
pub struct Reader {
    /// The finished items by `output_index`. Two items can be open at the same time, so
    /// they can finish in another order.
    items: BTreeMap<u64, Block>,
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
        "reasoning" => Some(Block::Reasoning { data: item.clone() }),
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

/// The error in an event or a response.
fn error(from: &Value) -> LlmError {
    let code = from["error"]["code"].as_str().or(from["code"].as_str());
    let kind = kind_of(code).unwrap_or(LlmErrorKind::Refused);
    let message = message(from).or(code).unwrap_or("unknown error");
    LlmError::new(kind, message)
}

/// What a code says about the error. The field `type` is of no use: gateways send
/// `server_error` for a model that does not exist.
pub fn kind_of(code: Option<&str>) -> Option<LlmErrorKind> {
    Some(match code? {
        "context_length_exceeded" => LlmErrorKind::ContextOverflow,
        "rate_limit_exceeded" | "server_error" | "server_is_overloaded" | "slow_down" => {
            LlmErrorKind::Temporary
        }
        // A limit that does not go away soon.
        "insufficient_quota" | "subscription_sharing_usage_limit_exceeded" => LlmErrorKind::Refused,
        _ => return None,
    })
}

/// The message of an error body. There are several shapes.
pub fn message(body: &Value) -> Option<&str> {
    let places = [
        &body["error"]["message"],
        &body["message"],
        &body["detail"],
        &body["error"],
    ];
    places.into_iter().find_map(Value::as_str)
}
