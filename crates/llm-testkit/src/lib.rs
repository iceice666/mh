//! For the tests of the protocol plugins.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use contract_auth::AuthKind;
use contract_llm::{
    LlmError, LlmEvent, LlmProtocols, LlmSink, Protocol, ProtocolFn, ProtocolReply,
    ProtocolRequest, RegisterError, Secret,
};
use contract_session::SessionId;
use mh_core::{Context, Manifest, Plugin, Runtime, async_trait};
use serde_json::Value;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

#[derive(Clone, Default)]
struct Registry(Arc<Mutex<Option<(Protocol, ProtocolFn)>>>);

impl LlmProtocols for Registry {
    fn register(&self, _: &Context, p: Protocol, run: ProtocolFn) -> Result<(), RegisterError> {
        *self.0.lock().unwrap() = Some((p, run));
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
pub async fn serve(
    answer: String,
    hang: bool,
) -> (String, tokio::task::JoinHandle<(String, Value)>) {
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

pub fn http(status: &str, headers: &str, body: &str) -> String {
    format!("HTTP/1.1 {status}\r\nconnection: close\r\n{headers}\r\n{body}")
}

pub fn sse(events: &[Value]) -> String {
    let data: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
    http("200 OK", "", &format!(": keep-alive\n\n{data}"))
}

pub fn request(base_url: String) -> ProtocolRequest {
    ProtocolRequest {
        session: SessionId::new("s-1"),
        base_url,
        auth: AuthKind::ApiKey,
        secret: Secret::new("the-key"),
        headers: vec![("x-extra".into(), "1".into())],
        model: "m".into(),
        max_output: None,
        system: "sys".into(),
        messages: Vec::new(),
        tools: Vec::new(),
        native_web_search: false,
        reasoning: false,
        effort: None,
    }
}

/// Starts a protocol plugin, and gives the function that it registers for `protocol`.
pub async fn start(plugin: impl Plugin, protocol: Protocol) -> (Runtime, ProtocolFn) {
    let registry = Registry::default();
    let runtime = Runtime::new();
    runtime.add(Arc::new(registry.clone())).unwrap();
    runtime.add(Arc::new(plugin)).unwrap();
    runtime.start().await.unwrap();
    let (registered, run) = registry.0.lock().unwrap().take().unwrap();
    assert_eq!(registered, protocol);
    (runtime, run)
}

/// One call that gets `answer`: its result, and the text that was streamed.
pub async fn call(
    plugin: impl Plugin,
    protocol: Protocol,
    answer: String,
) -> (Result<ProtocolReply, LlmError>, String) {
    let (result, text, _) = call_all(plugin, protocol, answer).await;
    (result, text)
}

/// Like [`call`], and the reasoning that was streamed.
pub async fn call_all(
    plugin: impl Plugin,
    protocol: Protocol,
    answer: String,
) -> (Result<ProtocolReply, LlmError>, String, String) {
    let (runtime, run) = start(plugin, protocol).await;
    let (url, server) = serve(answer, false).await;
    let streamed = Arc::new(Mutex::new((String::new(), String::new())));
    let seen = streamed.clone();
    let sink = LlmSink::new(move |event| match event {
        LlmEvent::Text(text) | LlmEvent::PhasedText { text, .. } => {
            seen.lock().unwrap().0.push_str(&text)
        }
        LlmEvent::Reasoning(text) => seen.lock().unwrap().1.push_str(&text),
        LlmEvent::WebSearch { .. } => {}
        LlmEvent::Retry { .. } => unreachable!("only llm-core retries"),
    });
    let result = run.call((request(url), sink)).await.unwrap();
    server.await.unwrap();
    runtime.shutdown().await;
    let (text, reasoning) = streamed.lock().unwrap().clone();
    (result, text, reasoning)
}
