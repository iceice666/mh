//! Chat Completions and Anthropic Messages: one streaming call each way, put
//! back together into the message that has to go into the history.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use serde_json::{Map, Value, json};

const BASE: &str = "https://opencode.ai/inference/go";

#[derive(Clone, Copy, PartialEq)]
pub enum Protocol {
    Chat,
    Messages,
    /// Only its events; probes/responses-stream looks at the rest.
    Responses,
}

#[derive(Default)]
pub struct Run {
    pub name: String,
    pub status: u16,
    pub body: String,
    pub broken: Option<String>,
    pub events: Vec<(Duration, Value)>,
    /// The reply, in the form the protocol wants it back.
    pub reply: Value,
    pub finish: String,
    pub usage: Map<String, Value>,
    /// Kinds of content in the order they began.
    pub order: Vec<String>,
    /// A kind of content went on after a later one had begun.
    pub interleaved: bool,
    /// The stream had the event that says it is whole.
    pub whole: bool,
    /// We stopped reading.
    pub cut: bool,
    /// When we stopped reading, counted from the request.
    pub ended: Duration,
    /// The longest time without a byte.
    pub byte_gap: Duration,
}

pub struct Client {
    pub http: reqwest::Client,
    pub key: String,
    pub session: String,
}

impl Client {
    pub fn new() -> Client {
        Client {
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .read_timeout(Duration::from_secs(120))
                .user_agent("agent-probe/1.0")
                .build()
                .unwrap(),
            key: std::env::var("OPENCODE_API_KEY").expect("set OPENCODE_API_KEY"),
            session: format!("ses_probe_{}", std::process::id()),
        }
    }

    pub async fn call(&self, protocol: Protocol, name: &str, body: Value, limit: Duration) -> Run {
        let mut run = Run {
            name: name.into(),
            ..Run::default()
        };
        let request = match protocol {
            Protocol::Chat => self.http.post(format!("{BASE}/openai/v1/chat/completions")),
            Protocol::Responses => self.http.post(format!("{BASE}/openai/v1/responses")),
            Protocol::Messages => self
                .http
                .post(format!("{BASE}/anthropic/v1/messages"))
                .header("anthropic-version", "2023-06-01")
                .header("anthropic-beta", "thinking-binding-controls-2026-08-01"),
        };
        let start = Instant::now();
        let response = request
            .bearer_auth(&self.key)
            .header("x-opencode-session", &self.session)
            .json(&body)
            .send()
            .await;
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                run.broken = Some(error.to_string());
                return run;
            }
        };
        run.status = response.status().as_u16();
        if run.status != 200 {
            run.body = response.text().await.unwrap_or_default();
            run.save(&body);
            return run;
        }
        let bytes = std::sync::Mutex::new((start.elapsed(), Duration::ZERO));
        let silence = |now: Duration| {
            let mut seen = bytes.lock().unwrap();
            seen.1 = seen.1.max(now - seen.0);
            seen.0 = now;
            seen.1
        };
        let mut stream = response
            .bytes_stream()
            .inspect(|_| {
                silence(start.elapsed());
            })
            .eventsource();
        loop {
            let left = limit.saturating_sub(start.elapsed());
            match tokio::time::timeout(left, stream.next()).await {
                Err(_) => {
                    run.cut = true;
                    break;
                }
                Ok(None) => break,
                Ok(Some(Err(error))) => {
                    run.broken = Some(error.to_string());
                    break;
                }
                Ok(Some(Ok(event))) => {
                    let data = serde_json::from_str(&event.data)
                        .unwrap_or_else(|_| json!({"not_json": event.data}));
                    run.events.push((start.elapsed(), data));
                }
            }
        }
        run.ended = start.elapsed();
        run.byte_gap = silence(run.ended);
        match protocol {
            Protocol::Chat => run.read_chat(),
            Protocol::Messages => run.read_messages(),
            Protocol::Responses => {}
        }
        run.save(&body);
        run
    }
}

fn add(target: &mut Value, more: &str) {
    let old = target.as_str().unwrap_or("");
    *target = json!(format!("{old}{more}"));
}

impl Run {
    /// Notes that content of this kind goes on, and whether that is out of turn.
    fn goes_on(&mut self, kind: String) {
        if self.order.last() == Some(&kind) {
            return;
        }
        if self.order.contains(&kind) {
            self.interleaved = true;
        } else {
            self.order.push(kind);
        }
    }

    fn read_chat(&mut self) {
        let mut reply = json!({"role": "assistant", "content": null});
        let mut calls: BTreeMap<u64, Value> = BTreeMap::new();
        let events: Vec<Value> = self.events.iter().map(|(_, e)| e.clone()).collect();
        for event in events {
            if event["not_json"] == "[DONE]" {
                self.whole = true;
            }
            if let Some(usage) = event["usage"].as_object() {
                self.usage = usage.clone();
            }
            let choice = &event["choices"][0];
            if let Some(finish) = choice["finish_reason"].as_str() {
                self.finish = finish.into();
            }
            for (key, value) in choice["delta"].as_object().into_iter().flatten() {
                match (key.as_str(), value) {
                    ("role", _) | (_, Value::Null) => {}
                    ("tool_calls", Value::Array(parts)) => {
                        for part in parts {
                            let index = part["index"].as_u64().unwrap_or(0);
                            self.goes_on(format!("call{index}"));
                            let call = calls.entry(index).or_insert_with(
                                || json!({"type": "function", "function": {"name": "", "arguments": ""}}),
                            );
                            for (key, value) in part.as_object().unwrap() {
                                if key == "function" {
                                    for (key, value) in value.as_object().unwrap() {
                                        if let Some(text) = value.as_str() {
                                            add(&mut call["function"][key], text);
                                        }
                                    }
                                } else if key != "index" && !value.is_null() {
                                    call[key] = value.clone();
                                }
                            }
                        }
                    }
                    (_, Value::String(text)) if text.is_empty() => {}
                    (_, Value::String(text)) => {
                        self.goes_on(key.clone());
                        add(&mut reply[key], text);
                    }
                    (_, Value::Array(parts)) => {
                        self.goes_on(key.clone());
                        if !reply[key].is_array() {
                            reply[key] = json!([]);
                        }
                        reply[key]
                            .as_array_mut()
                            .unwrap()
                            .extend(parts.iter().cloned());
                    }
                    _ => {
                        self.goes_on(format!("{key}?"));
                    }
                }
            }
        }
        if !calls.is_empty() {
            reply["tool_calls"] = calls.into_values().collect();
        }
        self.reply = reply;
    }

    fn read_messages(&mut self) {
        let mut blocks: BTreeMap<u64, (Value, String)> = BTreeMap::new();
        let events: Vec<Value> = self.events.iter().map(|(_, e)| e.clone()).collect();
        for event in events {
            let index = event["index"].as_u64().unwrap_or(0);
            match event["type"].as_str().unwrap_or("") {
                "message_start" => {
                    self.usage = event["message"]["usage"]
                        .as_object()
                        .cloned()
                        .unwrap_or_default();
                }
                "content_block_start" => {
                    let block = event["content_block"].clone();
                    self.goes_on(format!("{}{index}", block["type"].as_str().unwrap_or("?")));
                    blocks.insert(index, (block, String::new()));
                }
                "content_block_delta" => {
                    let Some((block, input)) = blocks.get_mut(&index) else {
                        continue;
                    };
                    let kind = format!("{}{index}", block["type"].as_str().unwrap_or("?"));
                    for (key, value) in event["delta"].as_object().unwrap() {
                        match (key.as_str(), value.as_str()) {
                            ("type", _) | (_, None) => {}
                            ("partial_json", Some(text)) => input.push_str(text),
                            (_, Some(text)) => add(&mut block[key], text),
                        }
                    }
                    self.goes_on(kind);
                }
                "message_delta" => {
                    if let Some(reason) = event["delta"]["stop_reason"].as_str() {
                        self.finish = reason.into();
                    }
                    for (key, value) in event["usage"].as_object().into_iter().flatten() {
                        self.usage.insert(key.clone(), value.clone());
                    }
                }
                "message_stop" => self.whole = true,
                _ => {}
            }
        }
        let content: Vec<Value> = blocks
            .into_values()
            .map(|(mut block, input)| {
                if !input.is_empty() {
                    block["input"] = serde_json::from_str(&input).unwrap_or(json!({"bad": input}));
                }
                block
            })
            .collect();
        self.reply = json!({"role": "assistant", "content": content});
    }

    pub fn error(&self) -> Option<String> {
        if let Some(broken) = &self.broken {
            return Some(format!("broken: {broken}"));
        }
        if self.status != 200 {
            let text: String = self.body.split_whitespace().collect::<Vec<_>>().join(" ");
            return Some(format!(
                "{} {}",
                self.status,
                text.chars().take(420).collect::<String>()
            ));
        }
        self.events
            .iter()
            .find(|(_, e)| !e["error"].is_null())
            .map(|(at, e)| format!("200, after {} ms: {e}", at.as_millis()))
    }

    /// Tokens that went in, whatever part of them came from a cache.
    pub fn input(&self) -> u64 {
        let get = |name: &str| self.usage.get(name).and_then(Value::as_u64).unwrap_or(0);
        get("prompt_tokens")
            + get("input_tokens")
            + get("cache_read_input_tokens")
            + get("cache_creation_input_tokens")
    }

    /// The longest time without an event, up to where we stopped reading.
    pub fn gap(&self) -> Duration {
        let ends = self.events.iter().skip(1).map(|(at, _)| *at);
        let starts = self.events.iter().map(|(at, _)| *at);
        starts
            .zip(ends.chain([self.ended]))
            .map(|(a, b)| b - a)
            .max()
            .unwrap_or_default()
    }

    pub fn first(&self) -> Duration {
        self.events.first().map_or(Duration::ZERO, |(at, _)| *at)
    }

    fn save(&self, request: &Value) {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/llm-protocols");
        std::fs::create_dir_all(dir).unwrap();
        let request: String = request.to_string().chars().take(200_000).collect();
        let mut text = format!("{request}\n{}\n{}\n", self.status, self.body);
        for (at, event) in &self.events {
            writeln!(text, "{:>7} ms {event}", at.as_millis()).unwrap();
        }
        std::fs::write(
            format!("{dir}/{}.txt", self.name.replace([' ', '/', ','], "-")),
            text,
        )
        .unwrap();
    }
}
