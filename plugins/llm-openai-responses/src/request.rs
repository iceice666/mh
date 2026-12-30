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
    if !request.tools.is_empty() {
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
        let tools: Vec<_> = request.tools.iter().map(tool).collect();
        match request.auth {
            AuthKind::ApiKey => body["tools"] = json!(tools),
            // The plan of ChatGPT takes functions only as an item of the input.
            AuthKind::Siwc => {
                input.insert(
                    0,
                    json!({"type": "additional_tools", "role": "developer", "tools": tools}),
                );
            }
        }
    }
    body["input"] = json!(input);
    body
}

fn items(message: &Message) -> Vec<Value> {
    match message {
        Message::User { text } => {
            vec![json!({"type": "message", "role": "user", "content": text})]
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
