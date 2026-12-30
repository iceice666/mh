//! Probe before `contracts/llm` is written: what a real Responses stream looks
//! like, and what can be sent back in the next request.
//!
//!   cargo run --manifest-path probes/responses-stream/Cargo.toml -- go
//!   cargo run --manifest-path probes/responses-stream/Cargo.toml -- openai
//!   cargo run --manifest-path probes/responses-stream/Cargo.toml -- plan
//!
//! `go` needs OPENCODE_API_KEY and a Go subscription, `openai` needs
//! OPENAI_API_KEY, `plan` needs the token of probes/siwc in SIWC_ACCESS_TOKEN.
//! PROBE_MODEL picks another model. Every exchange is written to
//! target/responses-stream/. Keys are never printed or written.

mod client;

use std::time::{Duration, Instant};

use client::{Run, Target, client};
use futures_util::StreamExt;
use serde_json::{Value, json};

fn show(run: &Run) {
    println!("\n== {}", run.name);
    if run.events.is_empty() {
        println!("  {}", run.refusal());
        return;
    }
    println!("  {}", run.sequence());
    for item in run.items() {
        let keys: Vec<&String> = item.as_object().unwrap().keys().collect();
        let mut text = item.to_string();
        if text.len() > 330 {
            text = text.chars().take(330).collect::<String>() + "...";
        }
        println!("  item {keys:?}\n    {text}");
    }
    println!("  usage {}", run.usage());
    println!(
        "  first event {} ms, longest gap {} ms, total {} ms",
        run.first().as_millis(),
        run.gap().as_millis(),
        run.events.last().unwrap().0.as_millis()
    );
    if !run.completed() {
        println!("  {}", run.refusal());
    }
}

/// Independent calls, four at a time, shown in the order they were given.
async fn show_all(t: &Target, http: &reqwest::Client, calls: Vec<(String, Value)>) {
    let runs: Vec<Run> = futures_util::stream::iter(calls)
        .map(|(name, body)| async move { t.call(http, &name, body).await })
        .buffered(4)
        .collect()
        .await;
    runs.iter().for_each(show);
}

/// `read_file` and `list_dir`, as mh would declare them.
fn functions() -> Value {
    let function = |name: &str, about: &str| {
        json!({"type": "function", "name": name, "description": about, "strict": true,
            "parameters": {"type": "object", "properties": {"path": {"type": "string"}},
                "required": ["path"], "additionalProperties": false}})
    };
    json!([
        function("read_file", "Read a text file."),
        function("list_dir", "List a directory.")
    ])
}

fn namespaced() -> Value {
    json!([{"type": "namespace", "name": "fs", "description": "Files of the project.", "tools": functions()}])
}

const TASK: &str = "Read a.txt and b.txt, both in the same step. Each holds a number. \
    Then tell me the 17th digit of the product of the two numbers, counted from the left.";

fn user(text: &str) -> Value {
    json!({"type": "message", "role": "user", "content": text})
}

/// The output of a run, followed by a result for each of its tool calls.
fn answered(input: &[Value], run: &Run) -> Vec<Value> {
    let mut out = input.to_vec();
    let items = run.items();
    out.extend(items.iter().cloned());
    for call in items.iter().filter(|i| i["type"] == "function_call") {
        let text = if call["arguments"].as_str().unwrap_or("").contains("a.txt") {
            "918273645546372819"
        } else {
            "123456789987654321"
        };
        out.push(
            json!({"type": "function_call_output", "call_id": call["call_id"], "output": text}),
        );
    }
    out
}

async fn responses(t: &Target) {
    let http = client();
    let reasoning = json!({"effort": "medium", "summary": "auto"});
    let instructions =
        "You are a coding agent. Before you call tools, say in one sentence what you do.";

    show(
        &t.call(&http, "text", json!({"input": [user("Say exactly: hi")]}))
            .await,
    );

    // The three ways to declare a tool.
    let task = vec![user(TASK)];
    let ask = |tools: Value, input: Value| json!({"instructions": instructions, "reasoning": reasoning, "tools": tools, "input": input});
    let flat = t
        .call(&http, "tools flat", ask(functions(), json!(task)))
        .await;
    show(&flat);
    let grouped = t
        .call(&http, "tools namespace", ask(namespaced(), json!(task)))
        .await;
    show(&grouped);
    let mut with_tools =
        vec![json!({"type": "additional_tools", "role": "developer", "tools": functions()})];
    with_tools.extend(task.clone());
    show(
        &t.call(&http, "tools additional", ask(json!([]), json!(with_tools)))
            .await,
    );

    // From here on, the form that this target takes.
    let (tools, first) = if t.plan {
        (namespaced(), grouped)
    } else {
        (functions(), flat)
    };
    let history = answered(&task, &first);
    let second = t
        .call(&http, "round trip", ask(tools.clone(), json!(history)))
        .await;
    show(&second);
    let mut third = answered(&history, &second);
    third.push(user("And the 18th digit? Answer with the digit only."));
    show(
        &t.call(&http, "third turn", ask(tools.clone(), json!(third)))
            .await,
    );

    // Changes to the history that mh could make.
    let edit = |f: &dyn Fn(&mut Value) -> bool| -> Vec<Value> {
        history
            .iter()
            .cloned()
            .filter_map(|mut i| f(&mut i).then_some(i))
            .collect()
    };
    let variants: Vec<(&str, Vec<Value>)> = vec![
        (
            "history without ids",
            edit(&|i| {
                if i["type"] != "function_call_output" {
                    i.as_object_mut().unwrap().remove("id");
                }
                true
            }),
        ),
        (
            "history without reasoning",
            edit(&|i| i["type"] != "reasoning"),
        ),
        (
            "history with damaged reasoning",
            edit(&|i| {
                if let Some(text) = i["encrypted_content"].as_str() {
                    let half = text.len() / 2;
                    i["encrypted_content"] =
                        json!(format!("{}AAAA{}", &text[..half], &text[half + 4..]));
                }
                true
            }),
        ),
        (
            "history with a call without output",
            edit(&|i| i["type"] != "function_call_output"),
        ),
    ];
    let mut calls: Vec<(String, Value)> = variants
        .into_iter()
        .map(|(name, input)| (name.to_string(), ask(tools.clone(), json!(input))))
        .collect();
    if !t.plan && t.session.is_some() {
        for other in ["gpt-5.6-luna", "grok-4.7", "muse-ember-1.1"] {
            let mut body = ask(tools.clone(), json!(history));
            body["model"] = json!(other);
            calls.push((format!("history sent to {other}"), body));
        }
    }

    // How it says no.
    let hi = json!([user("Say exactly: hi")]);
    let refusals = [
        (
            "cut by max_output_tokens",
            json!({"input": [user("Count from 1 to 500 in words.")], "max_output_tokens": 40}),
        ),
        (
            "unknown model",
            json!({"input": hi, "model": "no-such-model"}),
        ),
        ("unknown field", json!({"input": hi, "no_such_field": 1})),
        (
            "system item",
            json!({"input": [{"type": "message", "role": "system", "content": "Be brief."}, user("Say hi")]}),
        ),
        (
            "developer item",
            json!({"input": [{"type": "message", "role": "developer", "content": "Be brief."}, user("Say hi")]}),
        ),
        ("input as a string", json!({"input": "Say exactly: hi"})),
        (
            "include encrypted reasoning",
            json!({"input": hi, "include": ["reasoning.encrypted_content"]}),
        ),
    ];
    calls.extend(refusals.map(|(name, body)| (name.to_string(), body)));
    show_all(t, &http, calls).await;
}

/// Does reasoning reach the next turn? The input tokens tell. One short think,
/// then the same follow-up with its reasoning kept, dropped, damaged, and
/// sent with another way to sign in.
async fn carry(t: &Target) {
    let http = &client();
    let input = vec![user(
        "How many integers from 1 to 200 are divisible by 6 or 10 but not by 15? Answer with the number only.",
    )];
    let body = |input: &[Value]| json!({"input": input, "reasoning": {"effort": "medium"}});
    let first = t.call(http, "carry, first turn", body(&input)).await;
    let mut kept = answered(&input, &first);
    kept.push(user("Add 1 to it. Answer with the number only."));
    let dropped: Vec<Value> = kept
        .iter()
        .filter(|i| i["type"] != "reasoning")
        .cloned()
        .collect();
    let mut damaged = kept.clone();
    for item in &mut damaged {
        if let Some(text) = item["encrypted_content"].as_str() {
            let half = text.len() / 2;
            item["encrypted_content"] =
                json!(format!("{}AAAA{}", &text[..half], &text[half + 4..]));
        }
    }
    let go = std::env::var("OPENCODE_API_KEY")
        .ok()
        .filter(|_| t.plan)
        .map(|key| Target {
            base: "https://opencode.ai/inference/go/openai/v1".into(),
            key,
            session: Some(format!("ses_probe_{}", std::process::id())),
            model: t.model.clone(),
            plan: false,
        });
    let elsewhere = async {
        match &go {
            Some(go) => Some(
                go.call(http, "carry, plan reasoning sent to Go", body(&kept))
                    .await,
            ),
            None => None,
        }
    };
    let (a, b, c, d) = tokio::join!(
        t.call(http, "carry, kept", body(&kept)),
        t.call(http, "carry, dropped", body(&dropped)),
        t.call(http, "carry, damaged", body(&damaged)),
        elsewhere,
    );
    println!("\n== does reasoning reach the next turn");
    for run in [Some(first), Some(a), Some(b), Some(c), d]
        .into_iter()
        .flatten()
    {
        let blocks = run
            .items()
            .iter()
            .filter(|i| i["encrypted_content"].is_string())
            .count();
        let usage = run.usage();
        println!(
            "  {}: input {}, reasoning {}, encrypted blocks {blocks}, completed {} {}",
            run.name,
            usage["input_tokens"],
            usage["output_tokens_details"]["reasoning_tokens"],
            run.completed(),
            if run.completed() {
                String::new()
            } else {
                run.refusal()
            }
        );
    }
}

/// A long think, for the silence between events, and a dropped stream.
async fn timing(t: &Target) {
    let http = client();
    let hard = "How many ways are there to tile a 4 by 10 rectangle with 1 by 2 dominoes so that no two \
        horizontal dominoes are directly above each other? Work it out carefully, then give the number.";
    let calls = [json!("auto"), Value::Null].map(|summary| {
        (
            format!("long think, summary {summary}").replace('"', ""),
            json!({"input": [user(hard)], "reasoning": {"effort": "high", "summary": summary}}),
        )
    });
    show_all(t, &http, calls.to_vec()).await;
    let body = json!({"model": t.model, "store": false, "stream": true,
        "input": [user("Count from 1 to 300 in words.")]});
    let response = t.request(&http, "responses", &body).send().await.unwrap();
    let mut stream = response.bytes_stream();
    let mut read = 0;
    while read < 6000 {
        match stream.next().await {
            Some(Ok(chunk)) => read += chunk.len(),
            _ => break,
        }
    }
    drop(stream);
    let start = Instant::now();
    let next = t
        .call(
            &http,
            "after a dropped stream",
            json!({"input": [user("Say exactly: hi")]}),
        )
        .await;
    println!(
        "\n== dropped a stream after {read} bytes; the next call completed: {} after {} ms",
        next.completed(),
        start.elapsed().as_millis()
    );
}

/// Models whose own protocol is another one, through the gateway's translation.
async fn translated(t: &Target) {
    let http = client();
    let chat = json!({"model": "gemini-4-argon", "stream": true, "stream_options": {"include_usage": true},
        "messages": [{"role": "user", "content": "Read a.txt with the tool."}],
        "tools": [{"type": "function", "function": {"name": "read_file", "description": "Read a text file.",
            "parameters": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}}}]});
    let run = t
        .call_raw(
            &http,
            "gemini through chat completions",
            "chat/completions",
            chat,
        )
        .await;
    println!("\n== {}: {}", run.name, run.status);
    for (at, event) in &run.events {
        println!(
            "  {:>6} ms {}",
            at.as_millis(),
            event.to_string().chars().take(420).collect::<String>()
        );
    }
    println!("  {}", run.body);
    let models = [
        "gemini-4-argon",
        "glm-5.3-flash",
        "claude-haiku-5-5",
        "muse-ember-1.1",
        "grok-4.7",
    ];
    let pairs: Vec<Vec<Run>> = futures_util::stream::iter(models)
        .map(|model| {
            let http = &http;
            async move {
                let input = vec![user(TASK)];
                let body = |input: &[Value]| json!({"model": model, "tools": functions(), "input": input, "reasoning": {"effort": "low", "summary": "auto"}});
                let first = t.call(http, &format!("{model} through responses"), body(&input)).await;
                let mut runs = Vec::new();
                if first.completed() {
                    let next = body(&answered(&input, &first));
                    runs.push(t.call(http, &format!("{model} round trip"), next).await);
                }
                runs.insert(0, first);
                runs
            }
        })
        .buffered(4)
        .collect()
        .await;
    pairs.iter().flatten().for_each(show);
}

/// Limits of the gateway, and what survives its translation.
async fn edges(t: &Target) {
    let http = &client();
    let hi = json!({"input": [user("Say exactly: hi")]});
    let with = |key: &str, session: Option<&str>| Target {
        base: t.base.clone(),
        key: key.into(),
        session: session.map(String::from),
        model: t.model.clone(),
        plan: false,
    };
    let refusals = async {
        let no_session = with(&t.key, None)
            .call(http, "no session header", hi.clone())
            .await;
        let bad_key = with("not-a-key", Some("ses_probe"))
            .call(http, "wrong key", hi.clone())
            .await;
        let previous = json!({"input": [user("hi")], "previous_response_id": "resp_0"});
        let previous = t.call(http, "previous_response_id", previous).await;
        vec![no_session, bad_key, previous]
    };
    let overflow = async {
        // About twice the context window, so it cannot be accepted and billed.
        let long = "417 ".repeat(1_100_000);
        vec![
            t.call(http, "context overflow", json!({"input": [user(&long)]}))
                .await,
        ]
    };
    let cache = async {
        let long: String = (0..700)
            .map(|i| format!("Rule {i}: keep value {}. ", i * 7919 % 1000))
            .collect();
        let mut runs = Vec::new();
        for turn in 1..=3 {
            let body = json!({"instructions": long, "prompt_cache_key": "probe", "input": [user(&format!("Say exactly: {turn}"))]});
            runs.push(t.call(http, &format!("cache, call {turn}"), body).await);
        }
        runs
    };
    let gemini = async {
        let mut tools = functions();
        for tool in tools.as_array_mut().unwrap() {
            tool.as_object_mut().unwrap().remove("strict");
        }
        let input = vec![user(
            "Read a.txt and b.txt in the same step, then say which number is larger.",
        )];
        let body =
            |input: &[Value]| json!({"model": "gemini-4-argon", "tools": tools, "input": input});
        let first = t
            .call(http, "gemini responses, not strict", body(&input))
            .await;
        let second = t
            .call(
                http,
                "gemini responses, round trip",
                body(&answered(&input, &first)),
            )
            .await;
        vec![first, second]
    };
    let gemini_chat = async {
        let tools = json!([{"type": "function", "function": {"name": "read_file", "description": "Read a text file.",
            "parameters": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}}}]);
        let ask = json!({"role": "user", "content": "Read a.txt with the tool, then repeat what it holds."});
        let body = |messages: Value| json!({"model": "gemini-4-argon", "stream": true, "tools": tools, "messages": messages});
        let first = t
            .call_raw(
                http,
                "gemini chat, first",
                "chat/completions",
                body(json!([ask])),
            )
            .await;
        let mut call = json!({"type": "function", "function": {"name": "", "arguments": ""}});
        for (_, event) in &first.events {
            let delta = &event["choices"][0]["delta"]["tool_calls"][0];
            if let Some(id) = delta["id"].as_str() {
                call["id"] = json!(id);
                call["function"]["name"] = delta["function"]["name"].clone();
            }
            if let Some(more) = delta["function"]["arguments"].as_str() {
                call["function"]["arguments"] = json!(format!(
                    "{}{more}",
                    call["function"]["arguments"].as_str().unwrap()
                ));
            }
        }
        let result = json!({"role": "tool", "tool_call_id": call["id"], "content": "918273"});
        let messages =
            json!([ask, {"role": "assistant", "content": null, "tool_calls": [call]}, result]);
        vec![
            first,
            t.call_raw(
                http,
                "gemini chat, round trip",
                "chat/completions",
                body(messages),
            )
            .await,
        ]
    };
    let (a, b, c, d, e) = tokio::join!(refusals, overflow, cache, gemini, gemini_chat);
    a.iter().chain(&b).chain(&c).chain(&d).for_each(show);
    for run in &e {
        println!("\n== {}: {} {}", run.name, run.status, run.body);
        for (_, event) in &run.events {
            println!("  {} {}", event["choices"][0], event["error"]);
        }
    }
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let env = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("set {name}"));
    let model = |default: &str| std::env::var("PROBE_MODEL").unwrap_or_else(|_| default.into());
    let openai = "https://api.openai.com/v1".to_string();
    let target = match args.first().map(String::as_str) {
        Some("go") => Target {
            base: "https://opencode.ai/inference/go/openai/v1".into(),
            key: env("OPENCODE_API_KEY"),
            session: Some(format!("ses_probe_{}", std::process::id())),
            model: model("gpt-6-luna"),
            plan: false,
        },
        Some("openai") => Target {
            base: openai,
            key: env("OPENAI_API_KEY"),
            session: None,
            model: model("gpt-6-luna"),
            plan: false,
        },
        Some("plan") => Target {
            base: openai,
            key: env("SIWC_ACCESS_TOKEN"),
            session: None,
            model: model("gpt-6.2-sol"),
            plan: true,
        },
        _ => {
            eprintln!(
                "usage: probe-responses-stream go|openai|plan [responses|carry|timing|translated|edges]"
            );
            std::process::exit(2);
        }
    };
    let part = args.get(1).map(String::as_str);
    let started = Instant::now();
    if part.is_none_or(|p| p == "responses") {
        responses(&target).await;
    }
    if part.is_none_or(|p| p == "carry") {
        carry(&target).await;
    }
    if part.is_none_or(|p| p == "timing") {
        timing(&target).await;
    }
    if target.session.is_some() && part.is_none_or(|p| p == "translated") {
        translated(&target).await;
    }
    if target.session.is_some() && part.is_none_or(|p| p == "edges") {
        edges(&target).await;
    }
    println!(
        "\ndone after {:?}",
        Duration::from_secs(started.elapsed().as_secs())
    );
}
