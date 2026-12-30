//! Sends one prompt, prints what happens, and reports how it ended.
//!
//! The text of the model goes to stdout and everything else to stderr.

mod print;

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context as _, bail};
use contract_agent::{
    AgentId, AgentService, Answer, RequestKey, SessionEvent, SessionId, SessionItem, SessionOpts,
    TurnOutcome, UserInput,
};
use futures_util::StreamExt as _;
use mh_core::{CancellationToken, Context, Manifest, Plugin, async_trait};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::print::Printer;

pub struct CliRun {
    request: Request,
    ready: CancellationToken,
    done: mpsc::UnboundedSender<bool>,
}

#[derive(Clone, Debug)]
pub struct Request {
    pub prompt: String,
    /// `None` makes a new session.
    pub session: Option<SessionId>,
    /// The working directory of a new session. `None` uses the default of the server.
    pub cwd: Option<PathBuf>,
}

impl CliRun {
    /// Waits for `ready` before it sends the prompt: the other plugins can still be
    /// registering their tools while this one starts. Then `done` gets whether the turn
    /// was completed.
    pub fn new(
        request: Request,
        ready: CancellationToken,
        done: mpsc::UnboundedSender<bool>,
    ) -> Self {
        Self {
            request,
            ready,
            done,
        }
    }
}

#[async_trait]
impl Plugin for CliRun {
    fn manifest(&self) -> Manifest {
        Manifest::new("cli-run").requires::<dyn AgentService>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let agent = ctx.require::<dyn AgentService>()?;
        let (request, ready) = (self.request.clone(), self.ready.clone());
        let (done, stop) = (self.done.clone(), ctx.cancel_token());
        ctx.spawn(async move {
            let work = async {
                ready.cancelled().await;
                run(&agent, request).await
            };
            let result = tokio::select! {
                result = work => result,
                () = stop.cancelled() => return,
            };
            let completed = result.unwrap_or_else(|error| {
                print::error(&format!("{error:#}"));
                false
            });
            // Nobody listens when mh is already stopping.
            let _ = done.send(completed);
        })?;
        Ok(())
    }
}

/// Returns whether the turn was completed.
async fn run(agent: &Arc<dyn AgentService>, request: Request) -> anyhow::Result<bool> {
    let new_key = || RequestKey(Uuid::new_v4().to_string());
    let session = match request.session {
        Some(session) => session,
        None => {
            let opts = SessionOpts {
                agent: AgentId::new("default"),
                model: None,
                parent: None,
                cwd: request.cwd,
            };
            let made = agent.create_session(opts, new_key()).await;
            made.context("cannot make a session")?
        }
    };
    let input = UserInput {
        text: request.prompt,
    };
    let turn = agent.prompt(session.clone(), input, new_key()).await;
    let turn = turn.context("cannot send the prompt")?;
    print::note(&format!("session {session}"));

    let mut events = agent.subscribe(session.clone(), None).await?;
    let mut printer = Printer::new(turn.clone());
    while let Some(item) = events.next().await {
        if let SessionItem::Durable { event, .. } = &item {
            match event {
                SessionEvent::ApprovalRequested {
                    approval,
                    turn: of_turn,
                    call,
                    ..
                } if *of_turn == turn => {
                    print::note(&format!("rejected `{}`: nobody can approve it", call.name));
                    let answer = agent.respond(session.clone(), approval.clone(), Answer::Reject);
                    if let Err(error) = answer.await {
                        print::error(&error.to_string());
                    }
                }
                SessionEvent::TurnEnded {
                    turn: ended,
                    outcome,
                    usage,
                } if *ended == turn => {
                    printer.end();
                    print::note(&format!(
                        "{} tokens in ({} cached), {} out",
                        usage.input, usage.cache_read, usage.output
                    ));
                    match outcome {
                        TurnOutcome::Completed => return Ok(true),
                        TurnOutcome::Cancelled { reason } => {
                            print::error(&format!("the turn was cancelled: {reason}"));
                        }
                        TurnOutcome::Failed { reason } => {
                            print::error(&format!("the turn failed: {reason}"));
                        }
                    }
                    return Ok(false);
                }
                _ => {}
            }
        }
        printer.item(item);
    }
    bail!("the events of the session stopped before the turn ended")
}
