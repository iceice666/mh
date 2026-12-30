use std::collections::BTreeMap;

use contract_llm::{
    Block, LlmError, LlmErrorKind, LlmEvent, LlmSink, ProtocolReply, StopReason, Usage,
};
use contract_session::ToolCallId;
use serde_json::{Map, Value, json};

use crate::REASONING;

/// The fields of [`REASONING`] that are text for a person.
const READABLE: [&str; 2] = ["reasoning_content", "reasoning"];

/// Puts a stream together.
#[derive(Default)]
pub struct Reader {
    text: String,
    /// The fields of [`REASONING`] that came. Text can come before the last of it.
    reasoning: Map<String, Value>,
    /// By `index`.
    calls: BTreeMap<u64, Call>,
    stop: Option<StopReason>,
    usage: Usage,
}

#[derive(Default)]
struct Call {
    id: String,
    name: String,
    arguments: String,
}

impl Reader {
    /// Takes one event. Returns the reply when this was the last one.
    pub fn read(
        &mut self,
        event: &Value,
        sink: &LlmSink,
    ) -> Result<Option<ProtocolReply>, LlmError> {
        if event == "[DONE]" {
            return self.finish().map(Some);
        }
        if !event["error"].is_null() {
            return Err(llm_http::error(event));
        }
        if event["usage"].is_object() {
            self.usage = usage(&event["usage"]);
        }
        let choice = &event["choices"][0];
        let delta = &choice["delta"];
        for field in ["content", "refusal"] {
            if let Some(text) = delta[field].as_str().filter(|text| !text.is_empty()) {
                self.text.push_str(text);
                sink.send(LlmEvent::Text(text.to_string()));
            }
        }
        for field in REASONING {
            self.think(field, &delta[field]);
        }
        // The same text can come in two fields. The first one that has it counts.
        let readable = READABLE.iter().find_map(|field| delta[*field].as_str());
        if let Some(text) = readable.filter(|text| !text.is_empty()) {
            sink.send(LlmEvent::Reasoning(text.to_string()));
        }
        for part in delta["tool_calls"].as_array().into_iter().flatten() {
            self.call(part);
        }
        match choice["finish_reason"].as_str() {
            None => {}
            Some("stop" | "tool_calls" | "function_call") => self.stop = Some(StopReason::Done),
            Some("length") => self.stop = Some(StopReason::MaxTokens),
            Some(other) => self.stop = Some(StopReason::Other(other.to_string())),
        }
        Ok(None)
    }

    fn think(&mut self, field: &str, part: &Value) {
        match (self.reasoning.get_mut(field), part) {
            (Some(Value::String(old)), Value::String(new)) => old.push_str(new),
            (Some(Value::Array(old)), Value::Array(new)) => old.extend(new.iter().cloned()),
            (None, Value::String(new)) if !new.is_empty() => {
                self.reasoning.insert(field.to_string(), json!(new));
            }
            (None, Value::Array(new)) if !new.is_empty() => {
                self.reasoning.insert(field.to_string(), json!(new));
            }
            _ => {}
        }
    }

    fn call(&mut self, part: &Value) {
        let id = part["id"].as_str().unwrap_or_default();
        let last = self.calls.last_key_value().map(|(index, _)| *index);
        // Some servers leave the index out. Then an id begins a new call.
        let index = part["index"].as_u64().unwrap_or(match last {
            Some(last) if id.is_empty() => last,
            Some(last) => last + 1,
            None => 0,
        });
        let call = self.calls.entry(index).or_default();
        // Some servers send the id and the name again with each part.
        if call.id.is_empty() {
            call.id = id.to_string();
        }
        let function = &part["function"];
        if call.name.is_empty() {
            call.name = function["name"].as_str().unwrap_or_default().to_string();
        }
        call.arguments
            .push_str(function["arguments"].as_str().unwrap_or_default());
    }

    fn finish(&mut self) -> Result<ProtocolReply, LlmError> {
        let Some(stop) = self.stop.take() else {
            let message = "the stream ended before the reply was complete";
            return Err(LlmError::new(LlmErrorKind::Temporary, message));
        };
        let mut content = Vec::new();
        if !self.reasoning.is_empty() {
            let data = Value::Object(std::mem::take(&mut self.reasoning));
            let readable = READABLE.iter().find_map(|field| data[*field].as_str());
            let summary = readable.unwrap_or_default().to_string();
            content.push(Block::Reasoning { data, summary });
        }
        if !self.text.is_empty() {
            content.push(Block::Text {
                text: std::mem::take(&mut self.text),
                phase: None,
            });
        }
        let calls = std::mem::take(&mut self.calls).into_values();
        content.extend(calls.map(|call| Block::ToolCall {
            id: ToolCallId(call.id),
            name: call.name,
            arguments: call.arguments,
        }));
        Ok(ProtocolReply {
            content,
            stop,
            usage: self.usage,
        })
    }
}

fn usage(usage: &Value) -> Usage {
    let tokens = |value: &Value| value.as_u64().unwrap_or(0);
    let details = &usage["prompt_tokens_details"];
    Usage {
        input: tokens(&usage["prompt_tokens"]),
        output: tokens(&usage["completion_tokens"]),
        cache_read: tokens(&details["cached_tokens"]),
        cache_write: tokens(&details["cache_write_tokens"]),
        cost: None,
    }
}
