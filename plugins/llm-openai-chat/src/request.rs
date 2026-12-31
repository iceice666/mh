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
        Message::User { text, images } if images.is_empty() => {
            json!({"role": "user", "content": text})
        }
        Message::User { text, images } => {
            let mut parts = Vec::new();
            if !text.is_empty() {
                parts.push(json!({"type": "text", "text": text}));
            }
            parts.extend(images.iter().map(|image| {
                let url = format!("data:{};base64,{}", image.media_type, image.data);
                json!({"type": "image_url", "image_url": {"url": url}})
            }));
            json!({"role": "user", "content": parts})
        }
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

#[cfg(test)]
mod tests {
    use contract_llm::Image;

    use super::*;

    /// The form that the models took in `probes/image-input`.
    #[test]
    fn a_picture_is_a_part_of_the_content() {
        let picture = Image {
            media_type: "image/png".into(),
            data: "aGk=".into(),
        };
        let with = Message::User {
            text: "What is this?".into(),
            images: vec![picture.clone()],
        };
        let expected = json!({"role": "user", "content": [
            {"type": "text", "text": "What is this?"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,aGk="}},
        ]});
        assert_eq!(message(&with), Some(expected));
        // Without a text there is no empty part.
        let only = Message::User {
            text: String::new(),
            images: vec![picture],
        };
        let content = &message(&only).unwrap()["content"];
        assert_eq!(content.as_array().map(Vec::len), Some(1));
        // Without a picture the content stays a text, as before.
        let plain = message(&Message::user("hi")).unwrap();
        assert_eq!(plain, json!({"role": "user", "content": "hi"}));
    }
}
