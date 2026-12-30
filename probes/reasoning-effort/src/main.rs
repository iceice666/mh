//! Probe before step 6: how each protocol takes a reasoning effort, and where the
//! readable reasoning is in the stream.
//!
//!   cargo run --manifest-path probes/reasoning-effort/Cargo.toml -- levels
//!   cargo run --manifest-path probes/reasoning-effort/Cargo.toml -- updates
//!
//! Needs OPENCODE_API_KEY and a Go subscription. Without an argument it runs both.
//! Every exchange is written to target/llm-protocols/.

// The same calls as probes/llm-protocols, so the same file.
#[allow(dead_code)]
#[path = "../../llm-protocols/src/wire.rs"]
mod wire;

use std::collections::BTreeMap;
use std::time::Duration;

use futures_util::future::join_all;
use serde_json::{Value, json};
use wire::{Client, Protocol, Run};

const LIMIT: Duration = Duration::from_secs(120);
/// Needs some thought, but not much.
const TASK: &str = "How many integers from 1 to 300 are divisible by 6 or 10 but not by 15? \
    Answer with the number only.";
const NEXT: &str = "And from 1 to 600?";

fn user(text: &str) -> Value {
    json!({"role": "user", "content": text})
}

/// A request with `effort` where the protocol wants it. `None` leaves it out.
fn body(protocol: Protocol, model: &str, effort: Option<&str>, messages: &[Value]) -> Value {
    let mut body = match protocol {
        Protocol::Chat => json!({"model": model, "stream": true,
            "stream_options": {"include_usage": true}, "messages": messages}),
        Protocol::Messages => json!({"model": model, "stream": true, "max_tokens": 16000,
            "thinking": {"type": "adaptive", "display": "summarized"}, "messages": messages}),
        Protocol::Responses => json!({"model": model, "stream": true, "store": false,
            "reasoning": {"summary": "auto"}, "input": messages}),
    };
    if let Some(effort) = effort {
        match protocol {
            Protocol::Chat => body["reasoning_effort"] = json!(effort),
            Protocol::Messages => body["output_config"] = json!({"effort": effort}),
            Protocol::Responses => body["reasoning"]["effort"] = json!(effort),
        }
    }
    body
}

/// What a stream said about reasoning.
#[derive(Default)]
struct Seen {
    /// The events that carry reasoning, and how many of each.
    kinds: BTreeMap<String, usize>,
    /// Characters of reasoning that a person can read.
    readable: usize,
    /// Reasoning tokens, when the usage counts them.
    tokens: Option<u64>,
    output: u64,
    answer: String,
    /// Responses: the items to send back.
    items: Vec<Value>,
}

fn seen(protocol: Protocol, run: &Run) -> Seen {
    let mut seen = Seen::default();
    let count = |kind: String, text: &Value, readable: bool, seen: &mut Seen| {
        *seen.kinds.entry(kind).or_default() += 1;
        if readable {
            seen.readable += text.as_str().map_or(0, |t| t.chars().count());
        }
    };
    for (_, event) in &run.events {
        match protocol {
            Protocol::Chat => {
                let delta = &event["choices"][0]["delta"];
                for key in ["reasoning_content", "reasoning"] {
                    if delta[key].as_str().is_some_and(|t| !t.is_empty()) {
                        count(format!("delta.{key}"), &delta[key], true, &mut seen);
                    }
                }
                for part in delta["reasoning_details"].as_array().into_iter().flatten() {
                    let kind = part["type"].as_str().unwrap_or("?");
                    count(format!("delta.reasoning_details[{kind}]"), &part["text"], false, &mut seen);
                }
                if let Some(text) = delta["content"].as_str() {
                    seen.answer.push_str(text);
                }
                let usage = &event["usage"];
                if usage.is_object() {
                    seen.tokens = usage["completion_tokens_details"]["reasoning_tokens"].as_u64();
                    seen.output = usage["completion_tokens"].as_u64().unwrap_or(0);
                }
            }
            Protocol::Messages => {
                let delta = &event["delta"];
                match delta["type"].as_str() {
                    Some("thinking_delta") => {
                        count("thinking_delta".into(), &delta["thinking"], true, &mut seen)
                    }
                    Some("signature_delta") => {
                        count("signature_delta".into(), &Value::Null, false, &mut seen)
                    }
                    Some("text_delta") => seen.answer.push_str(delta["text"].as_str().unwrap_or("")),
                    _ => {}
                }
                if event["type"] == "content_block_start" {
                    let block = &event["content_block"];
                    let kind = block["type"].as_str().unwrap_or("");
                    if kind.contains("thinking") {
                        count(format!("start[{kind}]"), &block["thinking"], true, &mut seen);
                    }
                }
                if event["type"] == "message_delta" {
                    seen.output = event["usage"]["output_tokens"].as_u64().unwrap_or(0);
                }
            }
            Protocol::Responses => {
                let kind = event["type"].as_str().unwrap_or("");
                if kind.contains("reasoning") {
                    let readable = kind.ends_with(".delta");
                    count(kind.to_string(), &event["delta"], readable, &mut seen);
                }
                if kind == "response.output_text.delta" {
                    seen.answer.push_str(event["delta"].as_str().unwrap_or(""));
                }
                if kind == "response.output_item.done" {
                    if event["item"]["type"] == "reasoning" {
                        let parts = event["item"]["summary"].as_array().map_or(0, Vec::len);
                        count(format!("item[reasoning, {parts} summary parts]"), &Value::Null, false, &mut seen);
                    }
                    seen.items.push(event["item"].clone());
                }
                let usage = &event["response"]["usage"];
                if usage.is_object() {
                    seen.tokens = usage["output_tokens_details"]["reasoning_tokens"].as_u64();
                    seen.output = usage["output_tokens"].as_u64().unwrap_or(0);
                }
            }
        }
    }
    seen
}

fn line(what: &str, run: &Run, seen: &Seen) {
    let result = match run.error() {
        Some(error) => error.chars().take(230).collect(),
        None => {
            let tokens = seen.tokens.map_or("-".to_string(), |t| t.to_string());
            let answer: String = seen.answer.trim().chars().take(12).collect();
            format!(
                "ok, {:>5} ms, output {:>5}, reasoning tokens {tokens:>5}, readable {:>5} chars, \
                 answer {answer:?}, {:?}",
                run.ended.as_millis(),
                seen.output,
                seen.readable,
                seen.kinds
            )
        }
    };
    println!("  {what:<44} {result}");
}

fn name(protocol: Protocol) -> &'static str {
    match protocol {
        Protocol::Chat => "chat",
        Protocol::Messages => "messages",
        Protocol::Responses => "responses",
    }
}

/// Every level that the list names, one that it does not name, and none.
async fn levels(client: &Client) {
    use Protocol::{Chat, Messages, Responses};
    // The last level of each is not in the list of the model. The two at the end have no
    // list at all.
    let models: [(Protocol, &str, &[&str]); 8] = [
        (Responses, "gpt-6-luna", &["none", "low", "high", "max", "minimal"]),
        (Responses, "grok-4.7", &["low", "xhigh", "max"]),
        (Messages, "claude-haiku-5-5", &["low", "high", "max", "none"]),
        (Messages, "qwen3.8-flash", &["low", "xhigh", "high"]),
        (Chat, "glm-5.3-flash", &["low", "high", "max", "medium"]),
        (Chat, "kimi-k3.2-flash", &["low", "max", "none"]),
        (Chat, "mimo-v2.6-flash", &["high"]),
        (Messages, "minimax-m3", &["high"]),
    ];
    let mut calls = Vec::new();
    for (protocol, model, efforts) in models {
        let efforts = efforts.iter().copied().map(Some).chain([None]);
        for effort in efforts {
            let what = format!("{} {model} {}", name(protocol), effort.unwrap_or("(absent)"));
            let request = body(protocol, model, effort, &[user(TASK)]);
            calls.push(async move {
                let run = client.call(protocol, &format!("effort {what}"), request, LIMIT).await;
                (protocol, what, run)
            });
        }
    }
    println!("\n== levels (the last level of each model is not in its list)");
    for (protocol, what, run) in join_all(calls).await {
        line(&what, &run, &seen(protocol, &run));
    }
}

/// The first reply as the protocol wants it back in the history.
fn history(protocol: Protocol, run: &Run, seen: &Seen) -> Vec<Value> {
    let mut all = vec![user(TASK)];
    match protocol {
        Protocol::Responses => all.extend(seen.items.iter().cloned()),
        _ => all.push(run.reply.clone()),
    }
    all.push(user(NEXT));
    all
}

/// The list says that these models cannot change the effort in a conversation.
async fn updates(client: &Client) {
    use Protocol::{Chat, Messages, Responses};
    let models = [
        (Chat, "glm-5.3-flash", "low", "max"),
        (Chat, "kimi-k3.2-flash", "low", "max"),
        (Messages, "qwen3.8-flash", "low", "xhigh"),
        (Responses, "grok-4.7", "low", "xhigh"),
        // This one can, to compare.
        (Messages, "claude-haiku-5-5", "low", "high"),
    ];
    let calls = models.map(|(protocol, model, first, second)| async move {
        let what = format!("{} {model}", name(protocol));
        let request = body(protocol, model, Some(first), &[user(TASK)]);
        let run = client.call(protocol, &format!("update {what} first"), request, LIMIT).await;
        let before = seen(protocol, &run);
        let messages = history(protocol, &run, &before);
        let next = |effort: &'static str| {
            let request = body(protocol, model, Some(effort), &messages);
            let name = format!("update {what} then {effort}");
            async move { client.call(protocol, &name, request, LIMIT).await }
        };
        let (same, other) = tokio::join!(next(first), next(second));
        (protocol, what, first, second, run, same, other)
    });
    println!("\n== a second turn with another effort");
    for (protocol, what, first, second, run, same, other) in join_all(calls).await {
        line(&format!("{what} {first}"), &run, &seen(protocol, &run));
        line(&format!("  then {first} again"), &same, &seen(protocol, &same));
        line(&format!("  then {second}"), &other, &seen(protocol, &other));
        println!("    input tokens: same {}, other {}", same.input(), other.input());
    }
}

#[tokio::main]
async fn main() {
    let part = std::env::args().nth(1);
    let part = part.as_deref();
    let client = Client::new();
    if part.is_none_or(|p| p == "levels") {
        levels(&client).await;
    }
    if part.is_none_or(|p| p == "updates") {
        updates(&client).await;
    }
}
