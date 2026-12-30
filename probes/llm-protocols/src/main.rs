//! Probe before `contracts/llm` is written: Chat Completions and Anthropic
//! Messages, next to what probes/responses-stream showed for Responses.
//!
//!   cargo run --manifest-path probes/llm-protocols/Cargo.toml -- chat
//!   cargo run --manifest-path probes/llm-protocols/Cargo.toml -- messages
//!   cargo run --manifest-path probes/llm-protocols/Cargo.toml -- binding
//!   cargo run --manifest-path probes/llm-protocols/Cargo.toml -- silence
//!
//! Needs OPENCODE_API_KEY and a Go subscription. Without an argument it runs
//! all four. Every exchange is written to target/llm-protocols/.

mod wire;

use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{Value, json};
use wire::{Client, Protocol, Run};

const LIMIT: Duration = Duration::from_secs(60);
const SYSTEM: &str = "You are a coding agent. Use the tools when a file has to be read.";
/// Makes a model think first and then call two tools.
const TASK: &str = "First work out how many integers from 1 to 200 are divisible by 6 or 10 but not by 15. \
    Then read a.txt and b.txt, both in the same step. Then say if the count is larger than the sum of the two files.";

fn short(text: impl ToString, n: usize) -> String {
    let text = text.to_string();
    if text.chars().count() <= n {
        return text;
    }
    text.chars().take(n).collect::<String>() + "..."
}

fn show(run: &Run) {
    println!("\n== {}", run.name);
    if let Some(error) = run.error() {
        println!("  {error}");
        if run.events.is_empty() {
            return;
        }
    }
    println!(
        "  order {:?}, interleaved {}, finish {:?}, whole {}{}",
        run.order,
        run.interleaved,
        run.finish,
        run.whole,
        if run.cut { ", we stopped reading" } else { "" }
    );
    println!(
        "  first event {} ms, longest gap {} ms, usage {}",
        run.first().as_millis(),
        run.gap().as_millis(),
        short(json!(run.usage), 420)
    );
}

fn parameters() -> Value {
    json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"], "additionalProperties": false})
}

fn tools(protocol: Protocol, about: &str) -> Value {
    match protocol {
        Protocol::Chat => {
            json!([{"type": "function", "function": {"name": "read_file", "description": about, "parameters": parameters()}}])
        }
        _ => {
            json!([{"name": "read_file", "description": about, "input_schema": parameters()}])
        }
    }
}

fn body(protocol: Protocol, model: &str, system: &str, tools: Value, messages: &[Value]) -> Value {
    match protocol {
        Protocol::Chat => {
            let mut all = vec![json!({"role": "system", "content": system})];
            all.extend(messages.iter().cloned());
            json!({"model": model, "stream": true, "stream_options": {"include_usage": true}, "tools": tools, "messages": all})
        }
        _ => {
            json!({"model": model, "stream": true, "max_tokens": 8000, "system": system,
            "thinking": {"type": "adaptive"}, "tools": tools, "messages": messages})
        }
    }
}

/// The results for every call in the reply, as the protocol wants them.
fn results(protocol: Protocol, reply: &Value) -> Vec<Value> {
    match protocol {
        Protocol::Chat => reply["tool_calls"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|call| json!({"role": "tool", "tool_call_id": call["id"], "content": "20"}))
            .collect(),
        _ => {
            let all: Vec<Value> = reply["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|b| b["type"] == "tool_use")
                .map(|b| json!({"type": "tool_result", "tool_use_id": b["id"], "content": "20"}))
                .collect();
            vec![json!({"role": "user", "content": all})]
        }
    }
}

const REASONING: [&str; 3] = ["reasoning_content", "reasoning", "reasoning_details"];

/// The reply without its reasoning.
fn without_reasoning(reply: &Value) -> Value {
    let mut reply = reply.clone();
    for key in REASONING {
        reply.as_object_mut().unwrap().remove(key);
    }
    if let Some(blocks) = reply["content"].as_array_mut() {
        blocks.retain(|b| !b["type"].as_str().unwrap_or("").contains("thinking"));
    }
    reply
}

/// The reply with the first reasoning in it changed by `f`.
fn change(reply: &Value, key: &str, f: impl Fn(&str) -> String) -> Value {
    let mut reply = reply.clone();
    if let Some(text) = reply[key].as_str().map(&f) {
        reply[key] = json!(text);
    }
    for block in reply["content"].as_array_mut().into_iter().flatten() {
        if let Some(text) = block[key].as_str().map(&f) {
            block[key] = json!(text);
        }
    }
    reply
}

fn damage(text: &str) -> String {
    let half = text.len() / 2;
    if text.len() < 12 || !text.is_ascii() {
        return format!("{text} damaged");
    }
    format!("{}AAAA{}", &text[..half], &text[half + 4..])
}

async fn all(client: &Client, protocol: Protocol, calls: Vec<(String, Value)>) -> Vec<Run> {
    futures_util::stream::iter(calls)
        .map(|(name, body)| async move { client.call(protocol, &name, body, LIMIT).await })
        .buffered(4)
        .collect()
        .await
}

/// One model: a turn with tools, then the same second turn with changes to
/// what came before it.
async fn model(client: &Client, protocol: Protocol, model: &str) -> (Vec<Run>, Value) {
    let about = "Read a text file.";
    let question = json!({"role": "user", "content": TASK});
    let make = |system: &str, about: &str, messages: &[Value]| {
        body(protocol, model, system, tools(protocol, about), messages)
    };
    let first = client
        .call(
            protocol,
            &format!("{model}, first turn"),
            make(SYSTEM, about, std::slice::from_ref(&question)),
            LIMIT,
        )
        .await;
    let reply = first.reply.clone();
    if first.error().is_some() || results(protocol, &reply).is_empty() {
        return (vec![first], reply);
    }
    let answers = results(protocol, &reply);
    let history = |reply: Value| {
        let mut out = vec![question.clone(), reply];
        out.extend(answers.iter().cloned());
        out
    };
    let kept = history(reply.clone());
    let mut asked_other = kept.clone();
    asked_other[0]["content"] = json!(TASK.replace("larger", "smaller"));
    let mut calls = vec![
        ("kept", make(SYSTEM, about, &kept)),
        (
            "no reasoning",
            make(SYSTEM, about, &history(without_reasoning(&reply))),
        ),
        (
            "system changed",
            make(&format!("{SYSTEM} Be brief."), about, &kept),
        ),
        ("tools changed", make(SYSTEM, "Read one text file.", &kept)),
        ("question changed", make(SYSTEM, about, &asked_other)),
        (
            "no results",
            make(
                SYSTEM,
                about,
                &[
                    question.clone(),
                    reply.clone(),
                    json!({"role": "user", "content": "Go on."}),
                ],
            ),
        ),
    ];
    if protocol == Protocol::Messages {
        calls.push((
            "signature damaged",
            make(SYSTEM, about, &history(change(&reply, "signature", damage))),
        ));
        calls.push((
            "thinking text changed",
            make(
                SYSTEM,
                about,
                &history(change(&reply, "thinking", |t| format!("{t} And so on."))),
            ),
        ));
    } else {
        calls.push((
            "reasoning changed",
            make(
                SYSTEM,
                about,
                &history(change(&reply, "reasoning_content", |_| {
                    "The count is 41.".into()
                })),
            ),
        ));
    }
    let named = calls
        .into_iter()
        .map(|(n, b)| (format!("{model}, {n}"), b))
        .collect();
    let mut runs = vec![first];
    runs.extend(all(client, protocol, named).await);
    (runs, reply)
}

fn table(runs: &[Run]) {
    println!("\n  {:<44}{:>7}  result", "second turn", "input");
    for run in &runs[1..] {
        println!(
            "  {:<44}{:>7}  {}",
            run.name,
            run.input(),
            run.error()
                .unwrap_or_else(|| format!("{} {:?}", run.finish, run.order))
        );
    }
}

async fn protocol(client: &Client, protocol: Protocol, models: &[&str]) {
    let done: Vec<(Vec<Run>, Value)> = futures_util::stream::iter(models)
        .map(|name| model(client, protocol, name))
        .buffered(2)
        .collect()
        .await;
    for (runs, reply) in &done {
        show(&runs[0]);
        let mut shape = reply.clone();
        for key in ["signature", "thinking", "data"].iter().chain(&REASONING) {
            shape = change(&shape, key, |t| format!("({} characters)", t.len()));
        }
        println!("  reply {}", short(shape, 900));
        table(runs);
    }

    // How it says no, and reasoning that another model made.
    let hi = [json!({"role": "user", "content": "Say exactly: hi"})];
    let name = models[0];
    let plain = body(
        protocol,
        name,
        SYSTEM,
        tools(protocol, "Read a text file."),
        &hi,
    );
    let with = |key: &str, value: Value| {
        let mut body = plain.clone();
        body[key] = value;
        body
    };
    let mut calls = vec![
        (
            "unknown model".to_string(),
            with("model", json!("no-such-model")),
        ),
        ("unknown field".into(), with("no_such_field", json!(1))),
        ("cut by max_tokens".into(), {
            let mut body = with("max_tokens", json!(60));
            body["messages"] =
                json!([{"role": "user", "content": "Count from 1 to 500 in words."}]);
            body
        }),
        (
            "context overflow".into(),
            with(
                "messages",
                json!([{"role": "user", "content": "417 ".repeat(1_100_000)}]),
            ),
        ),
    ];
    for (i, (_, reply)) in done.iter().enumerate() {
        let to = models[(i + 1) % models.len()];
        let answers = results(protocol, reply);
        if models.len() < 2 || reply.is_null() || answers.is_empty() {
            continue;
        }
        let mut messages = vec![json!({"role": "user", "content": TASK}), reply.clone()];
        messages.extend(answers);
        calls.push((
            format!("history of {} sent to {to}", models[i]),
            body(
                protocol,
                to,
                SYSTEM,
                tools(protocol, "Read a text file."),
                &messages,
            ),
        ));
    }
    all(client, protocol, calls).await.iter().for_each(show);
}

/// Thinking is bound to what came before it. This asks for the error, or for
/// the block to be dropped, instead of the default of the model.
async fn binding(client: &Client) {
    let p = Protocol::Messages;
    let name = "claude-haiku-5-5";
    let about = "Read a text file.";
    let question = json!({"role": "user", "content": TASK});
    let ask = body(
        p,
        name,
        SYSTEM,
        tools(p, about),
        std::slice::from_ref(&question),
    );
    let first = client.call(p, "binding, first turn", ask, LIMIT).await;
    let mut kept = vec![question, first.reply.clone()];
    kept.extend(results(p, &first.reply));
    let mut other_question = kept.clone();
    other_question[0]["content"] = json!(TASK.replace("larger", "smaller"));
    let mut two_tools = tools(p, about);
    two_tools.as_array_mut().unwrap().push(
        json!({"name": "list_dir", "description": "List a directory.", "input_schema": parameters()}),
    );
    let mut calls = Vec::new();
    for behavior in ["error", "drop_block"] {
        for (what, system, tools, messages) in [
            ("kept", SYSTEM.to_string(), tools(p, about), &kept),
            (
                "system changed",
                format!("{SYSTEM} Be brief."),
                tools(p, about),
                &kept,
            ),
            ("a tool added", SYSTEM.to_string(), two_tools.clone(), &kept),
            (
                "question changed",
                SYSTEM.to_string(),
                tools(p, about),
                &other_question,
            ),
        ] {
            let mut body = body(p, name, &system, tools, messages);
            body["thinking"]["block_binding"] = json!({"prefix_mismatch_behavior": behavior});
            calls.push((format!("{behavior}, {what}"), body));
        }
    }
    let mut runs = vec![first];
    runs.extend(all(client, p, calls).await);
    show(&runs[0]);
    table(&runs);
}

/// MiMo took as many tokens without its reasoning as with it. Who remembers?
async fn mimo(client: &Client) {
    let p = Protocol::Chat;
    let name = "mimo-v2.6-flash";
    let about = "Read a text file.";
    let question = json!({"role": "user", "content": TASK});
    let ask = body(
        p,
        name,
        SYSTEM,
        tools(p, about),
        std::slice::from_ref(&question),
    );
    let first = client.call(p, "mimo, first turn", ask, LIMIT).await;
    let send = |reply: Value| {
        let mut messages = vec![question.clone(), reply.clone()];
        messages.extend(results(p, &reply));
        body(p, name, SYSTEM, tools(p, about), &messages)
    };
    let bare = without_reasoning(&first.reply);
    let mut renamed = bare.clone();
    for (i, call) in renamed["tool_calls"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .enumerate()
    {
        call["id"] = json!(format!("call_{i}"));
    }
    let mut fresh = Client::new();
    fresh.session.push_str("_other");
    let (a, b, c, d) = tokio::join!(
        client.call(p, "mimo, kept", send(first.reply.clone()), LIMIT),
        client.call(p, "mimo, no reasoning", send(bare.clone()), LIMIT),
        fresh.call(
            p,
            "mimo, no reasoning, new session",
            send(bare.clone()),
            LIMIT
        ),
        client.call(p, "mimo, no reasoning, new call ids", send(renamed), LIMIT),
    );
    table(&[first, a, b, c, d]);
}

/// The longest silence in a stream when a model thinks as hard as it can. An
/// SSE comment is no event, but it does end a silence.
async fn silence(client: &Client) {
    let limit = Duration::from_secs(100);
    let hard = "Prove or disprove: every sufficiently large integer is the sum of at most four cubes of integers, \
        three of them positive. Check every step twice before you answer.";
    let ask = json!([{"role": "user", "content": hard}]);
    let claude = |display: &str| {
        json!({"model": "claude-haiku-5-5", "stream": true, "max_tokens": 60000, "messages": ask,
        "thinking": {"type": "adaptive", "display": display}, "output_config": {"effort": "max"}})
    };
    let chat = |model: &str| {
        json!({"model": model, "stream": true, "messages": ask, "reasoning_effort": "max",
        "stream_options": {"include_usage": true}})
    };
    let luna = |summary: Value| {
        json!({"model": "gpt-6-luna", "stream": true, "store": false, "input": ask,
        "reasoning": {"effort": "max", "summary": summary}})
    };
    let (m, c, r) = (Protocol::Messages, Protocol::Chat, Protocol::Responses);
    let runs = tokio::join!(
        client.call(
            m,
            "silence, claude-haiku-5-5 summarized",
            claude("summarized"),
            limit
        ),
        client.call(
            m,
            "silence, claude-haiku-5-5 omitted",
            claude("omitted"),
            limit
        ),
        client.call(c, "silence, glm-5.3-flash", chat("glm-5.3-flash"), limit),
        client.call(c, "silence, gpt-6-luna as chat", chat("gpt-6-luna"), limit),
        client.call(r, "silence, gpt-6-luna", luna(json!("auto")), limit),
        client.call(
            r,
            "silence, gpt-6-luna no summary",
            luna(Value::Null),
            limit
        ),
    );
    println!(
        "\n  {:<40}{:>8}{:>8}{:>18}{:>18}",
        "at max effort", "events", "seconds", "no event for", "no byte for"
    );
    for run in [&runs.0, &runs.1, &runs.2, &runs.3, &runs.4, &runs.5] {
        println!(
            "  {:<40}{:>8}{:>8}{:>15} ms{:>15} ms  {}",
            run.name,
            run.events.len(),
            run.ended.as_secs(),
            run.gap().as_millis(),
            run.byte_gap.as_millis(),
            run.error().unwrap_or_else(|| if run.cut {
                "we stopped reading".into()
            } else {
                "ended".into()
            })
        );
    }
}

#[tokio::main]
async fn main() {
    let part = std::env::args().nth(1);
    let part = part.as_deref();
    let client = Client::new();
    let env = |name: &str, default: &str| std::env::var(name).unwrap_or_else(|_| default.into());
    let chat = env(
        "PROBE_CHAT",
        "glm-5.3-flash kimi-k3.2-flash minimax-m3.1-flash mimo-v2.6-flash",
    );
    let messages = env(
        "PROBE_MESSAGES",
        "claude-haiku-5-5 qwen3.8-flash minimax-m3",
    );
    if part.is_none_or(|p| p == "chat") {
        protocol(
            &client,
            Protocol::Chat,
            &chat.split(' ').collect::<Vec<_>>(),
        )
        .await;
    }
    if part.is_none_or(|p| p == "messages") {
        protocol(
            &client,
            Protocol::Messages,
            &messages.split(' ').collect::<Vec<_>>(),
        )
        .await;
    }
    if part.is_none_or(|p| p == "binding") {
        tokio::join!(binding(&client), mimo(&client));
    }
    if part.is_none_or(|p| p == "silence") {
        silence(&client).await;
    }
}
