//! Calls against a server in this process that sends recorded shapes.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use contract_auth::AuthKind;
use contract_llm::{
    Block, LlmError, LlmErrorKind, LlmEvent, LlmProtocols, LlmSink, Message, Protocol, ProtocolFn,
    ProtocolReply, ProtocolRequest, RegisterError, Secret, StopReason, ToolSpec,
};
use contract_session::ToolCallId;
use llm_openai_responses::LlmOpenaiResponses;
use mh_core::{Context, Manifest, Plugin, Runtime, async_trait};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

#[derive(Clone, Default)]
struct Registry(Arc<Mutex<Option<ProtocolFn>>>);

impl LlmProtocols for Registry {
    fn register(&self, _: &Context, p: Protocol, run: ProtocolFn) -> Result<(), RegisterError> {
        assert_eq!(p, Protocol::OpenaiResponses);
        *self.0.lock().unwrap() = Some(run);
        Ok(())
    }
}

#[async_trait]
impl Plugin for Registry {
    fn manifest(&self) -> Manifest {
        Manifest::new("registry").provides::<dyn LlmProtocols>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        ctx.provide::<dyn LlmProtocols>(Arc::new(self.clone()))?;
        Ok(())
    }
}

/// Answers one request and returns it: the head and the JSON body. With `hang` the
/// connection stays open after the answer until the client closes it.
async fn serve(answer: String, hang: bool) -> (String, tokio::task::JoinHandle<(String, Value)>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut got = Vec::new();
        let (head, body) = loop {
            let mut chunk = [0; 4096];
            let n = socket.read(&mut chunk).await.unwrap();
            assert!(n > 0, "the request ended early");
            got.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&got).into_owned();
            if let Some((head, body)) = text.split_once("\r\n\r\n")
                && let Ok(body) = serde_json::from_str(body)
            {
                break (head.to_ascii_lowercase(), body);
            }
        };
        socket.write_all(answer.as_bytes()).await.unwrap();
        if hang {
            let closed = async { while socket.read(&mut [0; 64]).await.is_ok_and(|n| n > 0) {} };
            let closed = tokio::time::timeout(Duration::from_secs(10), closed).await;
            closed.expect("the client closes the connection");
        }
        (head, body)
    });
    (url, task)
}

fn http(status: &str, headers: &str, body: &str) -> String {
    format!("HTTP/1.1 {status}\r\nconnection: close\r\n{headers}\r\n{body}")
}

fn sse(events: &[Value]) -> String {
    let data: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
    http("200 OK", "", &format!(": keep-alive\n\n{data}"))
}

fn request(base_url: String) -> ProtocolRequest {
    ProtocolRequest {
        base_url,
        auth: AuthKind::ApiKey,
        secret: Secret::new("the-key"),
        headers: vec![("x-extra".into(), "1".into())],
        model: "m".into(),
        system: "sys".into(),
        messages: Vec::new(),
        tools: Vec::new(),
    }
}

async fn plugin() -> (Runtime, ProtocolFn) {
    let registry = Registry::default();
    let runtime = Runtime::new();
    runtime.add(Arc::new(registry.clone())).unwrap();
    runtime.add(Arc::new(LlmOpenaiResponses)).unwrap();
    runtime.start().await.unwrap();
    let run = registry.0.lock().unwrap().take().unwrap();
    (runtime, run)
}

async fn call(answer: String) -> (Result<ProtocolReply, LlmError>, String) {
    let (runtime, run) = plugin().await;
    let (url, server) = serve(answer, false).await;
    let text = Arc::new(Mutex::new(String::new()));
    let seen = text.clone();
    let sink = LlmSink::new(move |event| match event {
        LlmEvent::Text(text) => seen.lock().unwrap().push_str(&text),
        LlmEvent::Retry { .. } => unreachable!("only llm-core retries"),
    });
    let result = run.call((request(url), sink)).await.unwrap();
    server.await.unwrap();
    runtime.shutdown().await;
    let text = text.lock().unwrap().clone();
    (result, text)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reply_is_put_together() {
    let reasoning =
        json!({"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "x"});
    let answer = sse(&[
        json!({"type": "response.created", "response": {}}),
        json!({"type": "response.output_item.done", "output_index": 0, "item": reasoning}),
        json!({"type": "response.output_text.delta", "output_index": 1, "delta": "I'll "}),
        json!({"type": "response.output_text.delta", "output_index": 1, "delta": "read"}),
        // The items finish in another order than they began.
        json!({"type": "response.output_item.done", "output_index": 2, "item":
            {"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "read_file", "arguments": "{\"path\": 1"}}),
        json!({"type": "response.output_item.done", "output_index": 1, "item":
            {"type": "message", "phase": "commentary", "content": [{"type": "output_text", "text": "I'll read"}]}}),
        json!({"type": "response.something_new"}),
        json!({"type": "response.completed", "response": {"usage": {"input_tokens": 100, "output_tokens": 20,
            "input_tokens_details": {"cached_tokens": 60, "cache_write_tokens": 4}}}}),
    ]);
    let (result, text) = call(answer).await;
    let reply = result.unwrap();
    assert_eq!(text, "I'll read");
    assert_eq!(reply.stop, StopReason::Done);
    let u = reply.usage;
    assert_eq!(
        (u.input, u.output, u.cache_read, u.cache_write),
        (100, 20, 60, 4)
    );
    let expected = [
        Block::Reasoning { data: reasoning },
        Block::Text {
            text: "I'll read".into(),
            phase: Some("commentary".into()),
        },
        Block::ToolCall {
            id: ToolCallId::new("call_1"),
            name: "read_file".into(),
            arguments: "{\"path\": 1".into(),
        },
    ];
    assert_eq!(reply.content, expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_history_is_sent_back() {
    let (runtime, run) = plugin().await;
    let done = json!({"type": "response.completed", "response": {}});
    let (url, server) = serve(sse(&[done]), false).await;
    let mut request = request(url);
    request.messages = vec![
        Message::User { text: "hi".into() },
        Message::Assistant {
            origin: None,
            content: vec![
                Block::Reasoning {
                    data: json!({"type": "reasoning", "id": "rs_1", "encrypted_content": "x"}),
                },
                Block::Text {
                    text: "t".into(),
                    phase: Some("commentary".into()),
                },
                Block::ToolCall {
                    id: ToolCallId::new("c"),
                    name: "n".into(),
                    arguments: "{}".into(),
                },
            ],
        },
        Message::ToolResult {
            call: ToolCallId::new("c"),
            content: "no".into(),
            is_error: true,
        },
    ];
    request.tools = vec![ToolSpec {
        name: "n".into(),
        description: "d".into(),
        parameters: json!({"type": "object"}),
    }];
    run.call((request, LlmSink::new(|_| {})))
        .await
        .unwrap()
        .unwrap();
    let (head, body) = server.await.unwrap();
    assert!(head.starts_with("post /v1/responses "), "{head}");
    assert!(head.contains("authorization: bearer the-key"));
    assert!(head.contains("x-extra: 1"));
    let expected = json!({
        "model": "m", "stream": true, "store": false, "instructions": "sys",
        "input": [
            {"type": "message", "role": "user", "content": "hi"},
            {"type": "reasoning", "encrypted_content": "x"},
            {"type": "message", "role": "assistant", "phase": "commentary",
             "content": [{"type": "output_text", "text": "t"}]},
            {"type": "function_call", "call_id": "c", "name": "n", "arguments": "{}"},
            {"type": "function_call_output", "call_id": "c", "output": "Error: no"},
        ],
        "tools": [{"type": "function", "name": "n", "description": "d",
            "parameters": {"type": "object"}, "strict": false}],
    });
    assert_eq!(body, expected);
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn failures_are_told_apart() {
    use LlmErrorKind::{Auth, ContextOverflow, Refused, Temporary};
    let body = |code: &str| {
        json!({"error": {"message": "why", "type": "server_error", "code": code}}).to_string()
    };
    let error =
        |code: &str| sse(&[json!({"type": "error", "error": {"message": "why", "code": code}})]);
    let failed = json!({"type": "response.failed", "response": {"error": {"code": "server_error", "message": "why"}}});
    for (answer, kind, message) in [
        (http("401 Unauthorized", "", &body("x")), Auth, "401: why"),
        (
            http("400 Bad Request", "", "{\"detail\": \"why\"}"),
            Refused,
            "400: why",
        ),
        (
            http("502 Bad Gateway", "", "<p>oops</p>"),
            Temporary,
            "502: <p>oops</p>",
        ),
        (
            http("429 Too Many", "retry-after: 9\r\n", &body("x")),
            Temporary,
            "429: why",
        ),
        (
            http(
                "429 Too Many",
                "",
                &body("subscription_sharing_usage_limit_exceeded"),
            ),
            Refused,
            "429: why",
        ),
        (
            http("307 Moved", "location: http://127.0.0.1:1/\r\n", "gone"),
            Refused,
            "307: gone",
        ),
        (error("context_length_exceeded"), ContextOverflow, "why"),
        (error("validation_error"), Refused, "why"),
        (sse(&[failed]), Temporary, "why"),
        (
            sse(&[]),
            Temporary,
            "the stream ended before the reply was complete",
        ),
    ] {
        let got = call(answer.clone()).await.0.unwrap_err();
        assert_eq!(
            (got.kind, got.message.as_str()),
            (kind, message),
            "{answer}"
        );
        let wait = answer
            .contains("retry-after")
            .then(|| Duration::from_secs(9));
        assert_eq!(got.retry_after, wait);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cut_reply_says_so() {
    let cut = json!({"type": "response.incomplete", "response":
        {"incomplete_details": {"reason": "max_output_tokens"}, "usage": {"output_tokens": 5}}});
    let reply = call(sse(&[cut])).await.0.unwrap();
    assert_eq!(reply.stop, StopReason::MaxTokens);
    assert_eq!(reply.usage.output, 5);
}

#[tokio::test(flavor = "multi_thread")]
async fn dropping_the_call_closes_the_connection() {
    let (runtime, run) = plugin().await;
    let delta = json!({"type": "response.output_text.delta", "delta": "x"});
    let (url, server) = serve(sse(&[delta]), true).await;
    let (started, wait) = tokio::sync::mpsc::unbounded_channel();
    let sink = LlmSink::new(move |_| {
        let _ = started.send(());
    });
    let mut wait = wait;
    let running = run.call((request(url), sink));
    tokio::select! {
        _ = running => panic!("the stream is still open"),
        _ = wait.recv() => {}
    }
    server.await.unwrap();
    runtime.shutdown().await;
}
