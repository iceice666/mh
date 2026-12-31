use contract_llm::{Block, Image, Message, ProtocolRequest, ToolSpec};
use serde_json::{Value, json};

/// The protocol wants a limit. This one is for models whose own limit is not known.
const MAX_TOKENS: u64 = 32_000;
/// Enough for one reply, also when the model could write more.
const MOST_TOKENS: u64 = 64_000;

/// With `drop_thinking`, the API drops the thinking that does not fit to the messages
/// before it, instead of refusing the request. It is not the default, because it would
/// hide our own mistakes.
///
/// `thinking` is not sent to a model that is not known to reason: some models refuse
/// each of its values. With it, the thinking comes as a text that a person can read.
/// Without `display`, Claude sends only the signature.
pub fn body(request: &ProtocolRequest, drop_thinking: bool) -> Value {
    let max_tokens = request.max_output.unwrap_or(MAX_TOKENS).min(MOST_TOKENS);
    let mut body = json!({
        "model": request.model,
        "stream": true,
        "max_tokens": max_tokens,
        "messages": messages(&request.messages, request.native_web_search),
        // Marks the end of the request, so that the next one can read it from the cache.
        "cache_control": {"type": "ephemeral"},
    });
    if !request.system.is_empty() {
        body["system"] = json!(request.system);
    }
    if !request.tools.is_empty() || request.native_web_search {
        let tool = |tool: &ToolSpec| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "input_schema": tool.parameters,
            })
        };
        let mut tools: Vec<_> = request.tools.iter().map(tool).collect();
        if request.native_web_search {
            tools.push(json!({"type": "web_search_20250305", "name": "web_search"}));
        }
        body["tools"] = Value::Array(tools);
    }
    if request.reasoning {
        body["thinking"] = json!({"type": "adaptive", "display": "summarized"});
        if let Some(effort) = &request.effort {
            body["output_config"] = json!({"effort": effort});
        }
    }
    if drop_thinking {
        body["thinking"]["type"] = json!("adaptive");
        body["thinking"]["block_binding"] = json!({"prefix_mismatch_behavior": "drop_block"});
    }
    body
}

/// The results of the tools belong to the user here. Messages of the same role that
/// follow each other become one.
fn image(image: &Image) -> Value {
    json!({
        "type": "image",
        "source": {"type": "base64", "media_type": image.media_type, "data": image.data},
    })
}

fn messages(history: &[Message], search: bool) -> Vec<Value> {
    let mut out: Vec<(&str, Vec<Value>)> = Vec::new();
    for message in history {
        let (role, content) = match message {
            Message::User { text, images } => {
                // The pictures first: the model reads them better before the question.
                let mut parts: Vec<Value> = images.iter().map(image).collect();
                // An empty text is refused.
                if !text.is_empty() || parts.is_empty() {
                    parts.push(json!({"type": "text", "text": text}));
                }
                ("user", parts)
            }
            Message::Assistant { content, .. } => ("assistant", assistant(content, search)),
            Message::ToolResult {
                call,
                content,
                is_error,
            } => {
                let result = json!({
                    "type": "tool_result",
                    "tool_use_id": call,
                    "content": content,
                    "is_error": is_error,
                });
                ("user", vec![result])
            }
        };
        match out.last_mut() {
            Some((last, blocks)) if *last == role => blocks.extend(content),
            _ if content.is_empty() => {}
            _ => out.push((role, content)),
        }
    }
    let message = |(role, content)| json!({"role": role, "content": content});
    out.into_iter().map(message).collect()
}

/// The API needs the original encrypted results and citation references. The text
/// with Markdown links that follows a cited block is only for display and for
/// protocols that cannot read the original.
fn assistant(content: &[Block], search: bool) -> Vec<Value> {
    let mut out = Vec::new();
    let mut blocks = content.iter().peekable();
    while let Some(part) = blocks.next() {
        if search
            && let Some(data) = part.web_search_data()
            && (data["type"] == "server_tool_use" && data["name"] == "web_search"
                || data["type"] == "web_search_tool_result"
                || data["type"] == "text" && data["citations"].is_array())
        {
            out.push(data.clone());
            if data["type"] == "text" || data["content"]["type"] == "web_search_tool_result_error" {
                blocks.next_if(|next| matches!(next, Block::Text { .. }));
            }
            continue;
        }
        out.extend(block(part));
    }
    out
}

pub fn resume(body: &mut Value, content: &[Block]) {
    let messages = body["messages"]
        .as_array_mut()
        .expect("messages is an array");
    if messages
        .last()
        .is_some_and(|message| message["role"] == "assistant")
    {
        messages.pop();
    }
    messages.push(json!({"role": "assistant", "content": assistant(content, true)}));
}

/// `None` for what the API would refuse.
fn block(block: &Block) -> Option<Value> {
    match block {
        Block::Text { text, .. } if text.trim().is_empty() => None,
        Block::Text { text, .. } => Some(json!({"type": "text", "text": text})),
        Block::ToolCall {
            id,
            name,
            arguments,
        } => {
            // It must be an object. A call with broken arguments has an error as result.
            let input = serde_json::from_str(arguments).ok();
            let input = input.filter(Value::is_object).unwrap_or_else(|| json!({}));
            Some(json!({"type": "tool_use", "id": id, "name": name, "input": input}))
        }
        // Exactly as it came, also when its text is empty. The settings can send the
        // same model over another protocol now, so it can be something else.
        Block::Reasoning { data, .. } => {
            let kind = data["type"].as_str().unwrap_or_default();
            matches!(kind, "thinking" | "redacted_thinking").then(|| data.clone())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The form that the models took in `probes/image-input`.
    #[test]
    fn a_picture_is_a_block_before_the_text() {
        let picture = Image {
            media_type: "image/png".into(),
            data: "aGk=".into(),
        };
        let with = Message::User {
            text: "What is this?".into(),
            images: vec![picture.clone()],
        };
        let expected = json!([{"role": "user", "content": [
            {"type": "image",
             "source": {"type": "base64", "media_type": "image/png", "data": "aGk="}},
            {"type": "text", "text": "What is this?"},
        ]}]);
        assert_eq!(json!(messages(&[with], false)), expected);
        // An empty text would be refused, so it is left out.
        let only = Message::User {
            text: String::new(),
            images: vec![picture],
        };
        let sent = json!(messages(&[only], false));
        assert_eq!(sent[0]["content"].as_array().map(Vec::len), Some(1));
    }
}
