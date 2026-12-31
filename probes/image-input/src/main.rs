//! Probe before step 8: how each protocol takes a picture, and what the gateway does
//! with one for a model that does not take it.
//!
//!   cd probes/image-input && cargo run -- [large.png]
//!   cd probes/image-input && cargo run -- again larger.png
//!
//! Needs OPENCODE_API_KEY and a Go subscription. Every exchange is written to
//! target/llm-protocols/. The picture is red on the left and blue on the right.

// The same calls as probes/llm-protocols, so the same file.
#[allow(dead_code)]
#[path = "../../llm-protocols/src/wire.rs"]
mod wire;

use std::time::Duration;

use base64::Engine as _;
use futures_util::future::join_all;
use serde_json::{Value, json};
use wire::{Client, Protocol, Run};

const LIMIT: Duration = Duration::from_secs(120);
const TASK: &str = "Which color is the left half of the picture, and which the right half? \
    Answer with two words. If you see no picture, answer: none.";
const NEXT: &str = "Which half was red? Answer with one word.";

const PNG: &[u8] = include_bytes!("../assets/two.png");
const JPEG: &[u8] = include_bytes!("../assets/two.jpg");
const GIF: &[u8] = include_bytes!("../assets/two.gif");

fn base64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// A user message with a text and a picture, as the protocol wants it.
fn user(protocol: Protocol, text: &str, media_type: &str, bytes: &[u8]) -> Value {
    let data = base64(bytes);
    let url = format!("data:{media_type};base64,{data}");
    let content = match protocol {
        Protocol::Chat => json!([
            {"type": "text", "text": text},
            {"type": "image_url", "image_url": {"url": url}},
        ]),
        Protocol::Messages => json!([
            {"type": "image",
             "source": {"type": "base64", "media_type": media_type, "data": data}},
            {"type": "text", "text": text},
        ]),
        Protocol::Responses => json!([
            {"type": "input_text", "text": text},
            {"type": "input_image", "image_url": url},
        ]),
    };
    json!({"role": "user", "content": content})
}

fn body(protocol: Protocol, model: &str, messages: &[Value]) -> Value {
    match protocol {
        Protocol::Chat => json!({"model": model, "stream": true,
            "stream_options": {"include_usage": true}, "messages": messages}),
        Protocol::Messages => json!({"model": model, "stream": true, "max_tokens": 4000,
            "messages": messages}),
        Protocol::Responses => json!({"model": model, "stream": true, "store": false,
            "input": messages}),
    }
}

/// The text of the reply, and for Responses the items to send back.
fn answer(protocol: Protocol, run: &Run) -> (String, Vec<Value>) {
    let (mut text, mut items) = (String::new(), Vec::new());
    for (_, event) in &run.events {
        match protocol {
            Protocol::Chat => {
                text.push_str(event["choices"][0]["delta"]["content"].as_str().unwrap_or(""));
            }
            Protocol::Messages => {
                if event["delta"]["type"] == "text_delta" {
                    text.push_str(event["delta"]["text"].as_str().unwrap_or(""));
                }
            }
            Protocol::Responses => {
                if event["type"] == "response.output_text.delta" {
                    text.push_str(event["delta"].as_str().unwrap_or(""));
                }
                if event["type"] == "response.output_item.done" {
                    items.push(event["item"].clone());
                }
            }
        }
    }
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (text.chars().take(70).collect(), items)
}

fn name(protocol: Protocol) -> &'static str {
    match protocol {
        Protocol::Chat => "chat",
        Protocol::Messages => "messages",
        Protocol::Responses => "responses",
    }
}

fn line(what: &str, protocol: Protocol, run: &Run) {
    let (text, _) = answer(protocol, run);
    match run.error() {
        Some(error) => {
            let error: String = error.chars().take(230).collect();
            println!("  {what:<46} ERROR {error}");
        }
        None => println!("  {what:<46} in {:>5}  {text:?}", run.input()),
    }
}

async fn ask(client: &Client, protocol: Protocol, model: &str, kind: &str, bytes: &[u8]) -> Run {
    let media_type = format!("image/{}", kind.split(' ').next().unwrap_or(kind));
    let what = format!("image {} {model} {kind}", name(protocol));
    let request = body(protocol, model, &[user(protocol, TASK, &media_type, bytes)]);
    client.call(protocol, &what, request, LIMIT).await
}

/// One picture for each model, by the protocol that the list of the gateway names.
async fn each(client: &Client) {
    use Protocol::{Chat, Messages, Responses};
    let models = [
        (Chat, "kimi-k3.2-flash"),
        (Chat, "deepseek-v4.1-flash"),
        (Chat, "glm-5.3-flash"),
        (Chat, "minimax-m4"),
        (Messages, "claude-haiku-5-5"),
        (Messages, "qwen3.8-flash"),
        (Messages, "minimax-m4"),
        (Responses, "gpt-5.6-luna"),
        (Responses, "grok-4.7"),
    ];
    let calls = models.map(|(protocol, model)| async move {
        (protocol, model, ask(client, protocol, model, "png", PNG).await)
    });
    println!("\n== a PNG for each model");
    for (protocol, model, run) in join_all(calls).await {
        line(&format!("{} {model}", name(protocol)), protocol, &run);
    }
}

/// Other kinds of pictures, also kinds that the list does not name for the model, and a
/// kind that is not the one of the bytes.
async fn kinds(client: &Client) {
    use Protocol::{Chat, Messages, Responses};
    let cases: [(Protocol, &str, &str, &[u8]); 11] = [
        (Chat, "kimi-k3.2-flash", "jpeg", JPEG),
        (Chat, "kimi-k3.2-flash", "gif", GIF),
        (Chat, "glm-5.3-flash", "gif (not in its list)", GIF),
        (Chat, "kimi-k3.2-flash", "jpeg (the bytes are a PNG)", PNG),
        (Messages, "claude-haiku-5-5", "jpeg", JPEG),
        (Messages, "claude-haiku-5-5", "gif", GIF),
        (Messages, "claude-haiku-5-5", "jpeg (the bytes are a PNG)", PNG),
        (Responses, "gpt-5.6-luna", "jpeg", JPEG),
        (Responses, "gpt-5.6-luna", "gif", GIF),
        (Responses, "grok-4.7", "gif (not in its list)", GIF),
        (Responses, "gpt-5.6-luna", "jpeg (the bytes are a PNG)", PNG),
    ];
    let calls = cases.map(|(protocol, model, kind, bytes)| async move {
        (protocol, model, kind, ask(client, protocol, model, kind, bytes).await)
    });
    println!("\n== other kinds");
    for (protocol, model, kind, run) in join_all(calls).await {
        line(&format!("{} {model} {kind}", name(protocol)), protocol, &run);
    }
}

/// Models whose list has only text, and models by a protocol that the list does not
/// name for them.
async fn others(client: &Client) {
    use Protocol::{Chat, Messages, Responses};
    let cases = [
        (Chat, "glm-5.3", "only text in its list"),
        (Chat, "deepseek-v4-pro", "only text in its list"),
        (Chat, "gemini-4-argon", "not its protocol"),
        (Responses, "gemini-4-argon", "not its protocol"),
        (Messages, "kimi-k3.2-flash", "not its protocol"),
        (Chat, "claude-haiku-5-5", "not its protocol"),
        (Chat, "gpt-5.6-luna", "not its protocol"),
        (Messages, "gpt-5.6-luna", "not its protocol"),
    ];
    let calls = cases.map(|(protocol, model, why)| async move {
        (protocol, model, why, ask(client, protocol, model, "png", PNG).await)
    });
    println!("\n== models that should not get a picture this way");
    for (protocol, model, why, run) in join_all(calls).await {
        line(&format!("{} {model} ({why})", name(protocol)), protocol, &run);
    }
}

/// The picture stays in the history for the next question. The tokens say what it costs,
/// next to the same question without a picture.
async fn history(client: &Client) {
    use Protocol::{Chat, Messages, Responses};
    let models = [
        (Chat, "kimi-k3.2-flash"),
        (Messages, "claude-haiku-5-5"),
        (Responses, "gpt-5.6-luna"),
    ];
    let calls = models.map(|(protocol, model)| async move {
        let first = ask(client, protocol, model, "png", PNG).await;
        let (_, items) = answer(protocol, &first);
        let mut messages = vec![user(protocol, TASK, "image/png", PNG)];
        match protocol {
            Protocol::Responses => messages.extend(items),
            _ => messages.push(first.reply.clone()),
        }
        messages.push(json!({"role": "user", "content": NEXT}));
        let what = format!("image {} {model} next", name(protocol));
        let next = client.call(protocol, &what, body(protocol, model, &messages), LIMIT);
        let plain = json!({"role": "user", "content": TASK});
        let what = format!("image {} {model} no picture", name(protocol));
        let none = client.call(protocol, &what, body(protocol, model, &[plain]), LIMIT);
        let (next, none) = tokio::join!(next, none);
        (protocol, model, first, next, none)
    });
    println!("\n== the picture in the history, and the same question without it");
    for (protocol, model, first, next, none) in join_all(calls).await {
        line(&format!("{} {model}", name(protocol)), protocol, &first);
        line("  the next question", protocol, &next);
        line("  without a picture", protocol, &none);
    }
}

/// A large picture, to see who says no and how.
async fn large(client: &Client, file: &str) {
    use Protocol::{Chat, Messages, Responses};
    let bytes = std::fs::read(file).expect("the file can be read");
    println!("\n== a picture of {} bytes ({} as base64)", bytes.len(), base64(&bytes).len());
    let models = [
        (Chat, "kimi-k3.2-flash"),
        (Messages, "claude-haiku-5-5"),
        (Responses, "gpt-5.6-luna"),
    ];
    let bytes = &bytes;
    let calls = models.map(|(protocol, model)| async move {
        (protocol, model, ask(client, protocol, model, "png large", bytes).await)
    });
    for (protocol, model, run) in join_all(calls).await {
        line(&format!("{} {model}", name(protocol)), protocol, &run);
    }
}

/// What the first run left open: the small models of one maker read the small PNG
/// wrong, and one row was missing.
async fn again(client: &Client, file: &str) {
    use Protocol::Responses;
    let larger = std::fs::read(file).expect("the file can be read");
    let cases: [(&str, &str, &[u8]); 6] = [
        ("gpt-5.6-luna", "png", PNG),
        ("gpt-5.6-luna", "png 512", &larger),
        ("gpt-6-luna", "png", PNG),
        ("gpt-6-luna", "png 512", &larger),
        ("grok-4.7", "gif (not in its list)", GIF),
        ("muse-ember-1.1", "png", PNG),
    ];
    let calls = cases.map(|(model, kind, bytes)| async move {
        (model, kind, ask(client, Responses, model, kind, bytes).await)
    });
    println!("\n== once more");
    for (model, kind, run) in join_all(calls).await {
        line(&format!("responses {model} {kind}"), Responses, &run);
    }
}

#[tokio::main]
async fn main() {
    let client = Client::new();
    if std::env::args().nth(1).as_deref() == Some("again") {
        let file = std::env::args().nth(2).expect("a larger picture");
        return again(&client, &file).await;
    }
    each(&client).await;
    kinds(&client).await;
    others(&client).await;
    history(&client).await;
    if let Some(file) = std::env::args().nth(1) {
        large(&client, &file).await;
    }
}
