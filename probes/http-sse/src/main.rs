//! Probe for step 2a: the HTTP client and the event stream that
//! `llm-openai-responses` needs.
//!
//!   cargo run --manifest-path probes/http-sse/Cargo.toml
//!   cargo run --manifest-path probes/http-sse/Cargo.toml -- real
//!
//! Without an argument everything runs against servers in this process. With
//! `real` it sends requests without a key to the providers and prints how
//! they refuse.

mod server;
mod sse;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use server::{Script, Step};
use sse::{Event, Parser};

static FAILED: AtomicUsize = AtomicUsize::new(0);
static CHECKS: AtomicUsize = AtomicUsize::new(0);

fn check(name: &str, ok: bool, detail: impl AsRef<str>) {
    CHECKS.fetch_add(1, Ordering::Relaxed);
    if !ok {
        FAILED.fetch_add(1, Ordering::Relaxed);
    }
    println!(
        "  [{}] {name}: {}",
        if ok { "ok" } else { "FAIL" },
        detail.as_ref()
    );
}

fn note(text: impl AsRef<str>) {
    println!("  [--] {}", text.as_ref());
}

fn ms(d: Duration) -> String {
    format!("{:.1} ms", d.as_secs_f64() * 1000.0)
}

/// Every rule of the format that a provider may use, in one stream.
const TORTURE: &str = concat!(
    ": a comment, as providers send to keep the connection open\n",
    "event: response.created\n",
    "data: {\"type\":\"response.created\"}\n",
    "\n",
    "data: first line\n",
    "data: second line\n",
    "\n",
    "event: response.output_text.delta\r\n",
    "data: {\"delta\":\"h\u{e9}llo \u{4e16}\u{754c} \u{1f389}\"}\r\n",
    "\r\n",
    "data:no space after the colon\n",
    "\n",
    "id: 42\n",
    "retry: 1000\n",
    "data: with an id\n",
    "\n",
    "event: ping\n",
    "\n",
    "unknown: field\n",
    "data: [DONE]\n",
    "\n",
    "data: the stream ends before the blank line",
);

fn expected() -> Vec<Event> {
    let e = |event: &str, data: &str, id: Option<&str>| Event {
        event: event.into(),
        data: data.into(),
        id: id.map(String::from),
    };
    vec![
        e("response.created", "{\"type\":\"response.created\"}", None),
        e("message", "first line\nsecond line", None),
        e(
            "response.output_text.delta",
            "{\"delta\":\"h\u{e9}llo \u{4e16}\u{754c} \u{1f389}\"}",
            None,
        ),
        e("message", "no space after the colon", None),
        e("message", "with an id", Some("42")),
        e("message", "[DONE]", Some("42")),
    ]
}

fn by_hand(chunks: &[&[u8]]) -> Vec<Event> {
    let mut parser = Parser::default();
    chunks.iter().flat_map(|c| parser.push(c)).collect()
}

async fn by_crate(chunks: &[&[u8]]) -> Result<Vec<Event>, String> {
    let chunks: Vec<Result<Vec<u8>, std::convert::Infallible>> =
        chunks.iter().map(|c| Ok(c.to_vec())).collect();
    let mut stream = futures_util::stream::iter(chunks).eventsource();
    let mut out = Vec::new();
    while let Some(event) = stream.next().await {
        let event = event.map_err(|e| e.to_string())?;
        out.push(Event {
            event: event.event,
            data: event.data,
            id: if event.id.is_empty() {
                None
            } else {
                Some(event.id)
            },
        });
    }
    Ok(out)
}

async fn parsers() {
    println!("\n1. The event stream format, cut at every byte");
    let bytes = TORTURE.as_bytes();
    let want = expected();
    let (mut hand_wrong, mut crate_wrong, mut crate_error) = (0, 0, String::new());
    for cut in 0..=bytes.len() {
        let chunks = [&bytes[..cut], &bytes[cut..]];
        hand_wrong += usize::from(by_hand(&chunks) != want);
        match by_crate(&chunks).await {
            Ok(got) => crate_wrong += usize::from(got != want),
            Err(e) => {
                crate_wrong += 1;
                crate_error = e;
            }
        }
    }
    let single: Vec<&[u8]> = bytes.chunks(1).collect();
    hand_wrong += usize::from(by_hand(&single) != want);
    let crate_single = by_crate(&single).await;
    crate_wrong += usize::from(crate_single.as_ref().ok() != Some(&want));
    let cuts = bytes.len() + 2;
    check(
        "the parser written by hand",
        hand_wrong == 0,
        format!("{hand_wrong} of {cuts} ways to cut gave other events"),
    );
    let detail = format!("{crate_wrong} of {cuts} ways to cut gave other events {crate_error}");
    if crate_wrong == 0 {
        check("eventsource-stream 0.2.3", true, detail);
    } else {
        note(format!("eventsource-stream 0.2.3: {detail}"));
        if let Ok(got) = by_crate(&[bytes]).await {
            for (i, (g, w)) in got
                .iter()
                .zip(&want)
                .enumerate()
                .filter(|(_, (g, w))| g != w)
            {
                note(format!("  event {i}: it gave {g:?}, the rules give {w:?}"));
            }
            if got.len() != want.len() {
                note(format!(
                    "  it gave {} events, the rules give {}",
                    got.len(),
                    want.len()
                ));
            }
        }
    }
}

fn routes() -> server::Routes {
    Arc::new(|path: &str| {
        match path {
        "/torture-bytes" => Script::events(
            TORTURE.as_bytes().chunks(1).flat_map(|b| [Step::Send(b.to_vec())]).collect(),
        ),
        "/tick" => Script::events(vec![Step::Tick]),
        "/stall" => Script::events(vec![Step::Send(server::tick_event(0)), Step::Send(server::tick_event(1)), Step::Stall]),
        "/long" => Script::events(
            (0..15).flat_map(|n| [Step::Send(server::tick_event(n)), Step::Sleep(Duration::from_millis(100))]).collect(),
        ),
        "/cut-clean" => Script::events(vec![Step::Send(server::tick_event(0)), Step::Send(server::tick_event(1))]),
        "/cut-abrupt" => Script::events(vec![
            Step::Send(server::tick_event(0)),
            Step::Send(server::tick_event(1)),
            Step::Sleep(Duration::from_millis(50)),
            Step::Abort,
        ]),
        "/slow-headers" => Script { delay_headers: Duration::from_secs(30), ..Script::events(vec![]) },
        "/429" => Script {
            status: "429 Too Many Requests",
            headers: vec![("content-type", "application/json".into()), ("retry-after", "2".into())],
            delay_headers: Duration::ZERO,
            steps: vec![Step::Send(br#"{"error":{"message":"slow down","type":"rate_limit_error","code":"rate_limit_exceeded"}}"#.to_vec())],
        },
        "/502" => Script {
            status: "502 Bad Gateway",
            headers: vec![("content-type", "text/html".into())],
            delay_headers: Duration::ZERO,
            steps: vec![Step::Send(b"<html>bad gateway</html>".to_vec())],
        },
        _ => Script { status: "404 Not Found", headers: vec![], delay_headers: Duration::ZERO, steps: vec![] },
    }
    })
}

/// How a stream ended.
#[derive(Debug)]
enum End {
    /// The body ended without an error.
    Clean,
    Error(reqwest::Error),
}

/// Reads events until the body ends or `limit` events have arrived.
async fn read_events(
    response: reqwest::Response,
    limit: usize,
) -> (Vec<Event>, Option<End>, reqwest::Response) {
    let mut response = response;
    let mut parser = Parser::default();
    let mut events = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                events.extend(parser.push(&chunk));
                if events.len() >= limit {
                    return (events, None, response);
                }
            }
            Ok(None) => return (events, Some(End::Clean), response),
            Err(e) => return (events, Some(End::Error(e)), response),
        }
    }
}

fn describe(e: &reqwest::Error) -> String {
    let mut kinds = Vec::new();
    for (name, yes) in [
        ("timeout", e.is_timeout()),
        ("connect", e.is_connect()),
        ("body", e.is_body()),
        ("decode", e.is_decode()),
        ("request", e.is_request()),
    ] {
        if yes {
            kinds.push(name);
        }
    }
    let mut text = e.to_string();
    let mut source = std::error::Error::source(e);
    while let Some(s) = source {
        text.push_str(&format!(" <- {s}"));
        source = s.source();
    }
    format!("kind [{}], {text}", kinds.join(", "))
}

async fn over(version: &str, base: String, seen: server::Seen, client: reqwest::Client) {
    println!("\n   over {version}:");
    let url = |path: &str| format!("{base}{path}");

    let response = client.get(url("/torture-bytes")).send().await.unwrap();
    let (events, end, _) = read_events(response, usize::MAX).await;
    check(
        "a stream that arrives one byte at a time",
        events == expected() && matches!(end, Some(End::Clean)),
        format!(
            "{} events, {:?}",
            events.len(),
            response_version(&client, &url("/429")).await
        ),
    );

    // Cancel: the caller drops the response in the middle of the stream.
    let response = client.get(url("/tick")).send().await.unwrap();
    let (events, _, response) = read_events(response, 5).await;
    let dropped = Instant::now();
    drop(response);
    let closed = seen.closed_at("/tick", Duration::from_secs(3)).await;
    check(
        "drop the response in the middle of the stream",
        closed.is_some() && events.len() >= 5,
        match closed {
            Some(at) => format!(
                "the server saw it {} later",
                ms(at.saturating_duration_since(dropped))
            ),
            None => "the server did not see it within 3 seconds".into(),
        },
    );

    // Cancel: the caller stops waiting before the first byte of the answer.
    let waiting = tokio::spawn({
        let (client, url) = (client.clone(), url("/slow-headers"));
        async move { client.get(url).send().await.map(|_| ()) }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let dropped = Instant::now();
    waiting.abort();
    let closed = seen
        .closed_at("/slow-headers", Duration::from_secs(3))
        .await;
    let detail = match closed {
        Some(at) => format!(
            "the server saw it {} later",
            ms(at.saturating_duration_since(dropped))
        ),
        None => "the server did not see it within 3 seconds".into(),
    };
    if version == "HTTP/1.1" {
        check(
            "drop the request before the answer starts",
            closed.is_some(),
            detail,
        );
    } else {
        // The test server for HTTP/2 only looks at the client after it has waited.
        note(format!(
            "drop the request before the answer starts: {detail} (this test server cannot see it)"
        ));
    }

    // The client is still usable, and for HTTP/2 the connection too.
    let before = seen.connections.load(Ordering::SeqCst);
    let again = client.get(url("/cut-clean")).send().await;
    let after = seen.connections.load(Ordering::SeqCst);
    check(
        "the next request after a cancel",
        again.is_ok(),
        format!("{} new connections", after - before),
    );

    // The server ends the body without the last event.
    let (events, end, _) = read_events(
        client.get(url("/cut-clean")).send().await.unwrap(),
        usize::MAX,
    )
    .await;
    check(
        "the body ends early but in order",
        events.len() == 2 && matches!(end, Some(End::Clean)),
        "no error: only the missing last event tells that the answer is not complete",
    );
    let (events, end, _) = read_events(
        client.get(url("/cut-abrupt")).send().await.unwrap(),
        usize::MAX,
    )
    .await;
    check(
        "the connection breaks in the middle of the body",
        events.len() == 2 && matches!(end, Some(End::Error(_))),
        match &end {
            Some(End::Error(e)) => describe(e),
            other => format!("{other:?}"),
        },
    );

    // A stall, with a limit on the time between two reads.
    let idle = reqwest::Client::builder().read_timeout(Duration::from_millis(300));
    let idle = if version == "HTTP/2" {
        idle.http2_prior_knowledge()
    } else {
        idle
    }
    .build()
    .unwrap();
    let start = Instant::now();
    let (events, end, _) =
        read_events(idle.get(url("/stall")).send().await.unwrap(), usize::MAX).await;
    let took = start.elapsed();
    check(
        "read_timeout of 300 ms, the server goes silent",
        events.len() == 2
            && matches!(&end, Some(End::Error(e)) if e.is_timeout())
            && took < Duration::from_millis(600),
        format!(
            "after {}: {}",
            ms(took),
            match &end {
                Some(End::Error(e)) => describe(e),
                other => format!("{other:?}"),
            }
        ),
    );
    let (events, end, _) =
        read_events(idle.get(url("/long")).send().await.unwrap(), usize::MAX).await;
    check(
        "read_timeout of 300 ms, a stream of 1.5 seconds that keeps talking",
        events.len() == 15 && matches!(end, Some(End::Clean)),
        format!("{} of 15 events", events.len()),
    );
    let total = reqwest::Client::builder().timeout(Duration::from_millis(500));
    let total = if version == "HTTP/2" {
        total.http2_prior_knowledge()
    } else {
        total
    }
    .build()
    .unwrap();
    let (events, end, _) =
        read_events(total.get(url("/long")).send().await.unwrap(), usize::MAX).await;
    note(format!(
        "timeout of 500 ms on the whole request, the same stream: {} of 15 events, then {}",
        events.len(),
        match &end {
            Some(End::Error(e)) => describe(e),
            other => format!("{other:?}"),
        }
    ));

    // Refusals.
    let response = client.get(url("/429")).send().await.unwrap();
    let (status, retry) = (
        response.status(),
        response.headers().get("retry-after").cloned(),
    );
    let body: serde_json::Value = response.json().await.unwrap();
    check(
        "a 429 with a JSON body",
        status == 429 && retry.is_some() && body["error"]["code"] == "rate_limit_exceeded",
        format!("send() returns Ok, status {status}, retry-after {retry:?}, body readable"),
    );
    let response = client.get(url("/502")).send().await.unwrap();
    let status = response.status();
    let body = response.text().await.unwrap();
    check(
        "a 502 with an HTML body",
        status == 502 && body.contains("bad gateway"),
        "the body is not JSON, the status is all there is",
    );
}

async fn response_version(client: &reqwest::Client, url: &str) -> reqwest::Version {
    client.get(url).send().await.unwrap().version()
}

async fn local() {
    parsers().await;

    println!("\n2. reqwest 0.13.6 against servers in this process");
    let (addr, seen) = server::http1(routes()).await;
    let client = reqwest::Client::builder().http1_only().build().unwrap();
    over("HTTP/1.1", format!("http://{addr}"), seen, client).await;

    let (addr, seen) = server::http2(routes()).await;
    let client = reqwest::Client::builder()
        .http2_prior_knowledge()
        .build()
        .unwrap();
    over("HTTP/2", format!("http://{addr}"), seen, client).await;

    println!("\n3. No server at all");
    let closed = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_millis(500))
        .build()
        .unwrap();
    let error = client
        .get(format!("http://{closed}/"))
        .send()
        .await
        .unwrap_err();
    check("connection refused", error.is_connect(), describe(&error));
    let start = Instant::now();
    let error = client
        .get("http://10.255.255.1:81/")
        .send()
        .await
        .unwrap_err();
    check(
        "connect_timeout of 500 ms, an address that does not answer",
        error.is_connect() && start.elapsed() < Duration::from_secs(2),
        format!("after {}: {}", ms(start.elapsed()), describe(&error)),
    );
}

/// Requests without a key. Shows how each provider refuses, and what is
/// public. Nothing of the user goes out.
async fn real() {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(20))
        .user_agent("probe-http-sse")
        .build()
        .unwrap();
    let body = serde_json::json!({"model": "none", "input": "hi", "stream": true, "max_tokens": 1,
        "messages": [{"role": "user", "content": "hi"}]});
    let requests = [
        ("POST", "https://api.openai.com/v1/responses"),
        ("POST", "https://api.openai.com/v1/chat/completions"),
        ("POST", "https://api.anthropic.com/v1/messages"),
        ("POST", "https://opencode.ai/zen/v1/responses"),
        ("POST", "https://opencode.ai/zen/v1/chat/completions"),
        ("POST", "https://opencode.ai/zen/v1/messages"),
        ("GET", "https://opencode.ai/zen/v1/models"),
        ("GET", "https://opencode.ai/inference/go/v1/models"),
    ];
    for (method, url) in requests {
        let request = if method == "GET" {
            client.get(url)
        } else {
            client.post(url).json(&body)
        };
        let start = Instant::now();
        match request.send().await {
            Err(e) => println!("\n{method} {url}\n  {}", describe(&e)),
            Ok(response) => {
                println!(
                    "\n{method} {url}\n  {} over {:?} after {}",
                    response.status(),
                    response.version(),
                    ms(start.elapsed())
                );
                for name in [
                    "content-type",
                    "retry-after",
                    "www-authenticate",
                    "x-request-id",
                    "request-id",
                ] {
                    if let Some(value) = response.headers().get(name) {
                        println!("  {name}: {}", value.to_str().unwrap_or("?"));
                    }
                }
                let text = response.text().await.unwrap_or_default();
                let shown: String = text.chars().take(1500).collect();
                println!(
                    "  body ({} bytes): {}",
                    text.len(),
                    shown.replace('\n', " ")
                );
            }
        }
    }
}

#[tokio::main]
async fn main() {
    if std::env::args().nth(1).as_deref() == Some("real") {
        return real().await;
    }
    local().await;
    let failed = FAILED.load(Ordering::Relaxed);
    println!(
        "\n{} checks, {} failed",
        CHECKS.load(Ordering::Relaxed),
        failed
    );
    std::process::exit(i32::from(failed != 0));
}
