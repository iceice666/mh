use contract_llm::{Block, Message, ProtocolRequest, ToolSpec};
use serde_json::{Value, json};

use crate::REASONING;

pub fn body(request: &ProtocolRequest) -> Value {
    let system =
        (!request.system.is_empty()).then(|| json!({"role": "system", "content": request.system}));
    let messages = request.messages.iter().filter_map(message);
    let mut body = json!({
        "model": request.model,
        "stream": true,
        // Without this there is no usage at all.
        "stream_options": {"include_usage": true},
        "messages": system.into_iter().chain(messages).collect::<Vec<_>>(),
    });
    if !request.tools.is_empty() {
        // Without `strict`: here the default is false.
        let tool = |tool: &ToolSpec| {
            json!({"type": "function", "function": {
                "name": tool.name,
                "description": tool.description,
                "parameters": tool.parameters,
            }})
        };
        body["tools"] = request.tools.iter().map(tool).collect();
    }
    if let Some(effort) = &request.effort {
        body["reasoning_effort"] = json!(effort);
    }
    body
}

fn message(message: &Message) -> Option<Value> {
    Some(match message {
        Message::User { text } => json!({"role": "user", "content": text}),
        Message::Assistant { content, .. } => return assistant(content),
        Message::ToolResult {
            call,
            content,
            is_error,
        } => {
            // The protocol has no field for a failure.
            let content = if *is_error {
                format!("Error: {content}")
            } else {
                content.clone()
            };
            json!({"role": "tool", "tool_call_id": call, "content": content})
        }
    })
}

/// `None` when nothing is left that this protocol can say.
fn assistant(content: &[Block]) -> Option<Value> {
    let mut message = json!({"role": "assistant", "content": null});
    let mut text = String::new();
    let mut calls = Vec::new();
    for block in content {
        match block {
            Block::Text { text: part, .. } => text.push_str(part),
            Block::ToolCall {
                id,
                name,
                arguments,
            } => calls.push(json!({
                "id": id,
                "type": "function",
                "function": {"name": name, "arguments": arguments},
            })),
            Block::Reasoning { data, .. } => {
                for field in REASONING {
                    if let Some(value) = data.get(field) {
                        message[field] = value.clone();
                    }
                }
            }
        }
    }
    if text.is_empty() && calls.is_empty() {
        return None;
    }
    if !text.is_empty() {
        message["content"] = json!(text);
    }
    if !calls.is_empty() {
        message["tool_calls"] = json!(calls);
    }
    Some(message)
}
