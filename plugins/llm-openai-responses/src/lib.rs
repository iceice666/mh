//! The OpenAI Responses protocol.
//!
//! What real streams look like is in `plans/milestones.md`, "Responses 的真實串流的結果".

mod request;
mod stream;

use std::time::Duration;

use contract_llm::{
    LlmError, LlmErrorKind, LlmProtocols, LlmSink, Protocol, ProtocolReply, ProtocolRequest,
};
use eventsource_stream::Eventsource as _;
use futures_util::StreamExt as _;
use mh_core::{Context, Manifest, Plugin, async_trait};
use reqwest::{Response, StatusCode};
use serde_json::Value;

use crate::stream::Reader;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// The longest time without a byte. Gateways send comments while a model thinks.
const READ_TIMEOUT: Duration = Duration::from_secs(120);

pub struct LlmOpenaiResponses;

#[async_trait]
impl Plugin for LlmOpenaiResponses {
    fn manifest(&self) -> Manifest {
        Manifest::new("llm-openai-responses").requires::<dyn LlmProtocols>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        // There is no limit for the whole request: it would cut a long reply.
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            // The conversation and our own headers would go to the other server.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("mh/", env!("CARGO_PKG_VERSION")))
            .build()?;
        let run = ctx.callback(move |(request, sink)| call(http.clone(), request, sink));
        let protocols = ctx.require::<dyn LlmProtocols>()?;
        protocols.register(&ctx, Protocol::OpenaiResponses, run)?;
        Ok(())
    }
}

/// One attempt. Dropping the future closes the connection, which is how a call is
/// cancelled.
async fn call(
    http: reqwest::Client,
    request: ProtocolRequest,
    sink: LlmSink,
) -> Result<ProtocolReply, LlmError> {
    let mut builder = http
        .post(format!("{}/responses", request.base_url))
        .bearer_auth(request.secret.expose())
        .json(&request::body(&request));
    for (name, value) in &request.headers {
        builder = builder.header(name, value);
    }
    let response = builder.send().await.map_err(lost)?;
    if !response.status().is_success() {
        return Err(refused(response).await);
    }

    // The type of the content is not checked: some streams come without one.
    let mut events = response.bytes_stream().eventsource();
    let mut reader = Reader::default();
    while let Some(event) = events.next().await {
        let event = event.map_err(|e| match e {
            eventsource_stream::EventStreamError::Transport(e) => lost(e),
            other => LlmError::new(LlmErrorKind::Temporary, format!("broken stream: {other}")),
        })?;
        let Ok(data) = serde_json::from_str::<Value>(&event.data) else {
            continue;
        };
        if let Some(reply) = reader.read(&data, &sink)? {
            return Ok(reply);
        }
    }
    // The body can end without an error although the reply is not whole.
    Err(LlmError::new(
        LlmErrorKind::Temporary,
        "the stream ended before the reply was complete",
    ))
}

/// An error of the connection.
fn lost(error: reqwest::Error) -> LlmError {
    let what = if error.is_timeout() {
        "the provider did not answer in time"
    } else if error.is_connect() {
        "cannot connect to the provider"
    } else if error.is_builder() {
        let message = format!("the request is not valid: {}", error.without_url());
        return LlmError::new(LlmErrorKind::Refused, message);
    } else {
        "lost the connection to the provider"
    };
    let error = error.without_url();
    LlmError::new(LlmErrorKind::Temporary, format!("{what}: {error}"))
}

/// Reads a response that is not a success.
async fn refused(response: Response) -> LlmError {
    let status = response.status();
    let retry_after = response.headers().get("retry-after");
    let retry_after = retry_after
        .and_then(|value| value.to_str().ok()?.trim().parse().ok())
        .map(Duration::from_secs);
    let text = response.text().await.unwrap_or_default();
    let body = serde_json::from_str(&text).unwrap_or(Value::Null);
    let message = match stream::message(&body) {
        Some(message) => message.to_string(),
        // It can be a page of HTML.
        None => text.chars().take(500).collect(),
    };
    let kind = match stream::kind_of(body["error"]["code"].as_str()) {
        Some(kind) => kind,
        None => match status {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => LlmErrorKind::Auth,
            StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS => LlmErrorKind::Temporary,
            status if status.is_server_error() => LlmErrorKind::Temporary,
            _ => LlmErrorKind::Refused,
        },
    };
    LlmError {
        kind,
        message: format!("{}: {}", status.as_u16(), message.trim()),
        retry_after,
    }
}
