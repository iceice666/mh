//! The OpenAI Chat Completions protocol.
//!
//! What real streams look like is in `plans/milestones.md`, "Chat Completions 和 Messages
//! 的真實串流的結果".

mod request;
mod stream;

use contract_llm::{LlmError, LlmProtocols, LlmSink, Protocol, ProtocolReply, ProtocolRequest};
use llm_http::Client;
use mh_core::{Context, Manifest, Plugin, async_trait};

use crate::stream::Reader;

/// The fields that carry reasoning. Which one a model uses can change from one day to
/// the next, so they are stored and sent back as they came.
const REASONING: [&str; 3] = ["reasoning_content", "reasoning", "reasoning_details"];

pub struct LlmOpenaiChat;

#[async_trait]
impl Plugin for LlmOpenaiChat {
    fn manifest(&self) -> Manifest {
        Manifest::new("llm-openai-chat").requires::<dyn LlmProtocols>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let http = llm_http::client()?;
        let run = ctx.callback(move |(request, sink)| call(http.clone(), request, sink));
        let protocols = ctx.require::<dyn LlmProtocols>()?;
        protocols.register(&ctx, Protocol::OpenaiChat, run)?;
        Ok(())
    }
}

/// One attempt. Dropping the future closes the connection, which is how a call is
/// cancelled.
async fn call(
    http: Client,
    request: ProtocolRequest,
    sink: LlmSink,
) -> Result<ProtocolReply, LlmError> {
    let post = llm_http::post(&http, &request, "chat/completions")
        .bearer_auth(request.secret.expose())
        .json(&request::body(&request));
    let mut reader = Reader::default();
    llm_http::stream(post, |event| reader.read(event, &sink)).await
}
