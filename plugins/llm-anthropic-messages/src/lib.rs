//! The Anthropic Messages protocol.
//!
//! What real streams look like is in `plans/milestones.md`, "Chat Completions 和 Messages
//! 的真實串流的結果".

mod request;
mod stream;

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use contract_llm::{
    LlmError, LlmErrorKind, LlmProtocols, LlmSink, Protocol, ProtocolReply, ProtocolRequest,
    StopReason,
};
use contract_session::SessionId;
use llm_http::Client;
use mh_core::{Context, Manifest, Plugin, async_trait};

use crate::stream::Reader;

const VERSION: &str = "2023-06-01";
/// Allows `block_binding`, see [`request::body`].
const BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";
/// The error has no code. Anthropic says that this part of the message stays the same.
const OTHER_CONVERSATION: &str = "The block is bound to a different conversation";
const TOO_LONG: &str = "prompt is too long";

pub struct LlmAnthropicMessages;

#[async_trait]
impl Plugin for LlmAnthropicMessages {
    fn manifest(&self) -> Manifest {
        Manifest::new("llm-anthropic-messages").requires::<dyn LlmProtocols>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let plugin = Arc::new(Messages {
            http: llm_http::client()?,
            dropping: Mutex::default(),
        });
        let run = ctx.callback(move |(request, sink)| {
            let plugin = plugin.clone();
            async move { plugin.call(request, sink).await }
        });
        let protocols = ctx.require::<dyn LlmProtocols>()?;
        protocols.register(&ctx, Protocol::AnthropicMessages, run)?;
        Ok(())
    }
}

struct Messages {
    http: Client,
    /// The sessions with thinking that does not fit to what is before it now. Their
    /// requests ask the API to drop it. After a restart, the error comes once more.
    dropping: Mutex<HashSet<SessionId>>,
}

impl Messages {
    /// One attempt. Dropping the future closes the connection, which is how a call is
    /// cancelled.
    async fn call(
        &self,
        request: ProtocolRequest,
        sink: LlmSink,
    ) -> Result<ProtocolReply, LlmError> {
        let dropping = || self.dropping.lock().unwrap_or_else(PoisonError::into_inner);
        let drop = dropping().contains(&request.session);
        match self.send(&request, &sink, drop).await {
            // The API says this before it streams anything.
            Err(error) if !drop && error.message.contains(OTHER_CONVERSATION) => {
                tracing::warn!(session = %request.session, "earlier thinking is dropped");
                dropping().insert(request.session.clone());
                self.send(&request, &sink, true).await
            }
            result => result,
        }
    }

    async fn send(
        &self,
        request: &ProtocolRequest,
        sink: &LlmSink,
        drop: bool,
    ) -> Result<ProtocolReply, LlmError> {
        let mut body = request::body(request, drop);
        let mut reader = Reader::default();
        let mut reply = self.stream(request, sink, drop, &body, &mut reader).await?;
        // A search can outlast a response. Resume the same assistant turn with all
        // the server blocks, without inventing a user message or a client tool result.
        if request.native_web_search {
            for _ in 0..5 {
                if !matches!(&reply.stop, StopReason::Other(reason) if reason == "pause_turn") {
                    break;
                }
                request::resume(&mut body, &reply.content);
                let next = self.stream(request, sink, drop, &body, &mut reader).await?;
                reply.usage = reply.usage.plus(next.usage);
                reply.content.extend(next.content);
                reply.stop = next.stop;
            }
        }
        Ok(reply)
    }

    async fn stream(
        &self,
        request: &ProtocolRequest,
        sink: &LlmSink,
        drop: bool,
        body: &serde_json::Value,
        reader: &mut Reader,
    ) -> Result<ProtocolReply, LlmError> {
        let mut post = llm_http::post(&self.http, request, "messages")
            .header("anthropic-version", VERSION)
            .json(body);
        if drop {
            post = post.header("anthropic-beta", BINDING_BETA);
        }
        let key = request.secret.expose();
        // The gateways take the key like the other protocols do.
        post = match request.base_url.starts_with("https://api.anthropic.com/") {
            true => post.header("x-api-key", key),
            false => post.bearer_auth(key),
        };
        let result = llm_http::stream(post, |event| reader.read(event, sink)).await;
        result.map_err(|mut error| {
            // This has no code either.
            if error.kind == LlmErrorKind::Refused && error.message.contains(TOO_LONG) {
                error.kind = LlmErrorKind::ContextOverflow;
            }
            error
        })
    }
}
