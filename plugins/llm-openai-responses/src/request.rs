use contract_auth::AuthKind;
use contract_llm::{Block, Message, ProtocolRequest};
use serde_json::{Value, json};

pub fn body(request: &ProtocolRequest) -> Value {
    let mut input: Vec<Value> = request.messages.iter().flat_map(items).collect();
    let mut body = json!({
        "model": request.model,
        "stream": true,
        // Nothing is kept at the provider, so the reasoning comes back encrypted.
        "store": false,
    });
    if !request.system.is_empty() {
        body["instructions"] = json!(request.system);
    }
    // A model that does not reason refuses this field.
    if request.reasoning {
        body["reasoning"] = json!({"summary": "auto"});
        if let Some(effort) = &request.effort {
            body["reasoning"]["effort"] = json!(effort);
        }
    }
    let tool = |tool: &contract_llm::ToolSpec| {
        json!({
            "type": "function",
            "name": tool.name,
            "description": tool.description,
            "parameters": tool.parameters,
            // Strict mode does not know optional parameters.
            "strict": false,
        })
    };
    let mut tools: Vec<_> = request.tools.iter().map(tool).collect();
    // The plan of ChatGPT takes functions only as an item of the input.
    if request.auth == AuthKind::Siwc && !tools.is_empty() {
        input.insert(
            0,
            json!({"type": "additional_tools", "role": "developer", "tools": tools}),
        );
        tools.clear();
    }
    // Hosted tools go at the top level for both kinds of authentication.
    if request.native_web_search {
        tools.push(json!({"type": "web_search"}));
    }
    if !tools.is_empty() {
        body["tools"] = Value::Array(tools);
    }
    body["input"] = json!(input);
    body
}

fn items(message: &Message) -> Vec<Value> {
    match message {
        Message::User { text, images } if images.is_empty() => {
            vec![json!({"type": "message", "role": "user", "content": text})]
        }
        Message::User { text, images } => {
            let mut parts = Vec::new();
            if !text.is_empty() {
                parts.push(json!({"type": "input_text", "text": text}));
            }
            parts.extend(images.iter().map(|image| {
                let url = format!("data:{};base64,{}", image.media_type, image.data);
                json!({"type": "input_image", "image_url": url})
            }));
            vec![json!({"type": "message", "role": "user", "content": parts})]
        }
        Message::Assistant { content, .. } => content.iter().filter_map(item).collect(),
        Message::ToolResult {
            call,
            content,
            is_error,
        } => {
            // The protocol has no field for a failure.
            let output = if *is_error {
                format!("Error: {content}")
            } else {
                content.clone()
            };
            vec![json!({"type": "function_call_output", "call_id": call, "output": output})]
        }
    }
}

fn item(block: &Block) -> Option<Value> {
    Some(match block {
        Block::Text { text, phase } => {
            let mut item = json!({
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": text}],
            });
            if let Some(phase) = phase {
                item["phase"] = json!(phase);
            }
            item
        }
        Block::ToolCall {
            id,
            name,
            arguments,
        } => json!({
            "type": "function_call",
            "call_id": id,
            "name": name,
            "arguments": arguments,
        }),
        // The settings can send the same model over another protocol now.
        Block::Reasoning { data, .. } if data["type"] != "reasoning" => return None,
        Block::Reasoning { data, .. } => {
            // The id names an item that the provider did not keep.
            let mut item = data.clone();
            if let Some(item) = item.as_object_mut() {
                item.remove("id");
            }
            item
        }
    })
}

#[cfg(test)]
mod tests {
    use contract_llm::Image;

    use super::*;

    /// The form that the models took in `probes/image-input`.
    #[test]
    fn a_picture_is_a_part_of_the_content() {
        let picture = Image {
            media_type: "image/jpeg".into(),
            data: "aGk=".into(),
        };
        let with = Message::User {
            text: "What is this?".into(),
            images: vec![picture],
        };
        let expected = json!([{"type": "message", "role": "user", "content": [
            {"type": "input_text", "text": "What is this?"},
            {"type": "input_image", "image_url": "data:image/jpeg;base64,aGk="},
        ]}]);
        assert_eq!(json!(items(&with)), expected);
        // Without a picture the content stays a text, as before.
        let plain = json!(items(&Message::user("hi")));
        assert_eq!(
            plain,
            json!([{"type": "message", "role": "user", "content": "hi"}])
        );
    }
}
