//! One streaming call, with everything that came back and when.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use serde_json::{Value, json};

pub struct Target {
    /// Base URL of the OpenAI protocols, without a slash at the end.
    pub base: String,
    pub key: String,
    /// OpenCode wants a stable id for each conversation.
    pub session: Option<String>,
    pub model: String,
    /// The limits of a ChatGPT plan: no flat function tools, fewer fields.
    pub plan: bool,
}

pub struct Run {
    pub name: String,
    pub status: u16,
    pub headers: Vec<(String, String)>,
    /// Time since the request was sent, and the event.
    pub events: Vec<(Duration, Value)>,
    /// The body of an answer that is not a stream.
    pub body: String,
    pub broken: Option<String>,
}

pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(120))
        .user_agent("agent-probe/1.0")
        .build()
        .unwrap()
}

impl Target {
    pub fn request(
        &self,
        http: &reqwest::Client,
        path: &str,
        body: &Value,
    ) -> reqwest::RequestBuilder {
        let mut request = http
            .post(format!("{}/{path}", self.base))
            .bearer_auth(&self.key)
            .json(body);
        if let Some(session) = &self.session {
            request = request.header("x-opencode-session", session);
        }
        request
    }

    /// Sends `body` to the Responses endpoint, with the fields every request has.
    pub async fn call(&self, http: &reqwest::Client, name: &str, body: Value) -> Run {
        let mut full = json!({"model": self.model, "store": false, "stream": true});
        for (key, value) in body.as_object().unwrap() {
            full[key] = value.clone();
        }
        self.call_raw(http, name, "responses", full).await
    }

    pub async fn call_raw(
        &self,
        http: &reqwest::Client,
        name: &str,
        path: &str,
        body: Value,
    ) -> Run {
        let mut run = Run {
            name: name.into(),
            status: 0,
            headers: Vec::new(),
            events: Vec::new(),
            body: String::new(),
            broken: None,
        };
        let start = Instant::now();
        let response = match self.request(http, path, &body).send().await {
            Ok(response) => response,
            Err(error) => {
                run.broken = Some(error.to_string());
                return run;
            }
        };
        run.status = response.status().as_u16();
        for (name, value) in response.headers() {
            let name = name.as_str();
            if name.contains("request-id")
                || name.contains("ratelimit")
                || name.starts_with("x-opencode")
                || name.starts_with("x-zen")
                || name == "retry-after"
                || name == "content-type"
            {
                run.headers
                    .push((name.into(), value.to_str().unwrap_or("?").into()));
            }
        }
        // A ChatGPT plan streams without calling it text/event-stream, so the
        // status decides.
        if run.status != 200 || run.header("content-type").starts_with("application/json") {
            run.body = response.text().await.unwrap_or_default();
            run.save(&body);
            return run;
        }
        let mut stream = response.bytes_stream().eventsource();
        while let Some(event) = stream.next().await {
            match event {
                Ok(event) => {
                    let data = serde_json::from_str(&event.data)
                        .unwrap_or_else(|_| json!({"type": "(not JSON)", "text": event.data}));
                    run.events.push((start.elapsed(), data));
                }
                Err(error) => {
                    run.broken = Some(error.to_string());
                    break;
                }
            }
        }
        run.save(&body);
        run
    }
}

impl Run {
    pub fn header(&self, name: &str) -> &str {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map_or("", |(_, v)| v)
    }

    /// The raw exchange, for reading by hand. The directory is ignored by git.
    fn save(&self, request: &Value) {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/responses-stream");
        std::fs::create_dir_all(dir).unwrap();
        let mut text = format!(
            "{request}\n{} {:?}\n{}\n",
            self.status, self.headers, self.body
        );
        for (at, event) in &self.events {
            writeln!(text, "{:>7} ms {event}", at.as_millis()).unwrap();
        }
        std::fs::write(
            format!("{dir}/{}.txt", self.name.replace([' ', '/'], "-")),
            text,
        )
        .unwrap();
    }

    pub fn last(&self) -> &Value {
        self.events.last().map_or(&Value::Null, |(_, e)| e)
    }

    pub fn ended_with(&self, kind: &str) -> bool {
        self.last()["type"] == kind
    }

    pub fn completed(&self) -> bool {
        self.ended_with("response.completed")
    }

    /// Items from `output_item.done`, in the order of `output_index`.
    pub fn items(&self) -> Vec<Value> {
        self.of("response.output_item.done")
            .map(|e| e["item"].clone())
            .collect()
    }

    pub fn of<'a>(&'a self, kind: &'a str) -> impl Iterator<Item = &'a Value> {
        self.events
            .iter()
            .map(|(_, e)| e)
            .filter(move |e| e["type"] == kind)
    }

    pub fn usage(&self) -> &Value {
        &self.last()["response"]["usage"]
    }

    /// Event types in order, with repeats folded.
    pub fn sequence(&self) -> String {
        let mut out: Vec<(String, usize)> = Vec::new();
        for (_, event) in &self.events {
            let kind = event["type"].as_str().unwrap_or("(no type)");
            let kind = kind.strip_prefix("response.").unwrap_or(kind).to_string();
            match out.last_mut() {
                Some((last, n)) if *last == kind => *n += 1,
                _ => out.push((kind, 1)),
            }
        }
        out.iter()
            .map(|(k, n)| {
                if *n > 1 {
                    format!("{k} x{n}")
                } else {
                    k.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub fn first(&self) -> Duration {
        self.events.first().map_or(Duration::ZERO, |(at, _)| *at)
    }

    /// The longest silence between two events.
    pub fn gap(&self) -> Duration {
        self.events
            .windows(2)
            .map(|w| w[1].0 - w[0].0)
            .max()
            .unwrap_or_default()
    }

    /// Why it did not complete, in one line.
    pub fn refusal(&self) -> String {
        if let Some(broken) = &self.broken {
            return format!("{} broken: {broken}", self.status);
        }
        if self.events.is_empty() {
            return format!(
                "{} {}",
                self.status,
                self.body.chars().take(400).collect::<String>()
            );
        }
        let last = self.last();
        if last["type"] == "error" {
            return format!("{} then {last}", self.status);
        }
        format!(
            "{} then {} error={} details={}",
            self.status,
            last["type"],
            last["response"]["error"],
            last["response"]["incomplete_details"]
        )
    }
}
