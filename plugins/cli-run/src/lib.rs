//! Sends one prompt, prints what happens, and reports how it ended.
//!
//! The text of the model goes to stdout and everything else to stderr.

mod print;

use std::io::IsTerminal as _;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context as _, bail};
use contract_agent::{
    AgentId, AgentService, Answer, RequestKey, SessionEvent, SessionId, SessionItem, SessionOpts,
    TurnOutcome, UserInput,
};
use futures_util::StreamExt as _;
use mh_core::{CancellationToken, Context, Manifest, Plugin, async_trait};
use rustix::termios::{QueueSelector, tcflush};
use tokio::sync::{mpsc, oneshot};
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
        let (done, stop, ctx_) = (self.done.clone(), ctx.cancel_token(), ctx.clone());
        ctx.spawn(async move {
            let work = async {
                ready.cancelled().await;
                run(&ctx_, &agent, request).await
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
async fn run(
    ctx: &Context,
    agent: &Arc<dyn AgentService>,
    request: Request,
) -> anyhow::Result<bool> {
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
                    printer.end();
                    let (agent, stop) = (agent.clone(), ctx.cancel_token());
                    let (session, approval) = (session.clone(), approval.clone());
                    let call = format!("{} {}", call.name, call.arguments);
                    // Not here: the turn can end while the user thinks.
                    ctx.spawn(async move {
                        let answer = tokio::select! {
                            answer = ask(call) => answer,
                            () = stop.cancelled() => return,
                        };
                        if let Err(error) = agent.respond(session, approval, answer).await {
                            print::error(&error.to_string());
                        }
                    })?;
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

/// Shows the whole call and waits for the user. Everything but a yes is a no.
async fn ask(call: String) -> Answer {
    if !std::io::stdin().is_terminal() {
        print::note(&format!(
            "rejected, because stdin is not a terminal: {call}"
        ));
        return Answer::Reject;
    }
    let (send, line) = oneshot::channel();
    // Not a thread of tokio: mh could not stop before the user pressed a key.
    std::thread::spawn(move || {
        // What was typed before is no answer to a question that nobody had seen.
        let _ = tcflush(std::io::stdin(), QueueSelector::IFlush);
        print::note(&format!("? {call}"));
        print::prompt("Run this? [y/N] ");
        let mut line = String::new();
        let read = std::io::stdin().read_line(&mut line);
        let _ = send.send(read.map(|_| line));
    });
    match line.await {
        Ok(Ok(line)) if is_yes(&line) => Answer::Approve,
        _ => Answer::Reject,
    }
}

fn is_yes(line: &str) -> bool {
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}
