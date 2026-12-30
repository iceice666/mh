//! The OpenAI Responses protocol.
//!
//! What real streams look like is in `plans/milestones.md`, "Responses 的真實串流的結果".

mod request;
mod stream;

use contract_llm::{LlmError, LlmProtocols, LlmSink, Protocol, ProtocolReply, ProtocolRequest};
use llm_http::Client;
use mh_core::{Context, Manifest, Plugin, async_trait};

use crate::stream::Reader;

pub struct LlmOpenaiResponses;

#[async_trait]
impl Plugin for LlmOpenaiResponses {
    fn manifest(&self) -> Manifest {
        Manifest::new("llm-openai-responses").requires::<dyn LlmProtocols>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let http = llm_http::client()?;
        let run = ctx.callback(move |(request, sink)| call(http.clone(), request, sink));
        let protocols = ctx.require::<dyn LlmProtocols>()?;
        protocols.register(&ctx, Protocol::OpenaiResponses, run)?;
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
    let post = llm_http::post(&http, &request, "responses")
        .bearer_auth(request.secret.expose())
        .json(&request::body(&request));
    let mut reader = Reader::default();
    llm_http::stream(post, |event| reader.read(event, &sink)).await
}
