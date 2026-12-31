//! Sends one prompt, prints what happens, and reports how it ended.
//!
//! The text of the model goes to stdout and everything else to stderr.

mod print;

use std::io::IsTerminal as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, bail};
use base64::Engine as _;
use contract_agent::{
    AgentError, AgentId, AgentService, Answer, Image, Prompted, Question, Reply, RequestKey,
    SessionEvent, SessionId, SessionItem, SessionOpts, TurnId, TurnOutcome, UserInput, WhenBusy,
};
use contract_remote::{LinkChanged, LinkState};
use futures_util::StreamExt as _;
use mh_core::{CancellationToken, Context, Manifest, Plugin, async_trait};
use rustix::termios::{QueueSelector, tcflush};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use uuid::Uuid;

use crate::print::Printer;

/// How long the server can be away while a request waits for it.
const PATIENCE: Duration = Duration::from_secs(60);
/// The time to tell the server about an interrupt. The core gives a task one second.
const LAST_WORDS: Duration = Duration::from_millis(800);

pub struct CliRun {
    request: Request,
    ready: CancellationToken,
    done: mpsc::UnboundedSender<bool>,
}

#[derive(Clone, Debug)]
pub struct Request {
    pub prompt: String,
    /// Files with pictures for the model.
    pub images: Vec<PathBuf>,
    /// `None` makes a new session.
    pub session: Option<SessionId>,
    /// The working directory of a new session. `None` uses the default of the server.
    pub cwd: Option<PathBuf>,
    /// The agent is in another process. It does not stop together with this one, so an
    /// interrupt has to cancel the turn.
    pub is_remote: bool,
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
        let (done, ctx_) = (self.done.clone(), ctx.clone());
        ctx.spawn(async move {
            let result = run(&ctx_, &agent, request, ready).await;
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
    ready: CancellationToken,
) -> anyhow::Result<bool> {
    let (stop, is_remote) = (ctx.cancel_token(), request.is_remote);
    let begin = async {
        ready.cancelled().await;
        begin(agent, request).await
    };
    let (session, turn) = tokio::select! {
        begun = begin => begun?,
        () = stop.cancelled() => return Ok(false),
    };
    print::note(&format!("session {session}"));
    if is_remote {
        report_link(ctx)?;
    }
    tokio::select! {
        result = follow(ctx, agent, session, turn.clone()) => result,
        () = stop.cancelled() => {
            if is_remote {
                let cancel = tokio::time::timeout(LAST_WORDS, agent.cancel(turn)).await;
                if !matches!(cancel, Ok(Ok(()))) {
                    print::note("the turn still runs on the server");
                }
            }
            Ok(false)
        }
    }
}

/// Sends the prompt.
async fn begin(
    agent: &Arc<dyn AgentService>,
    request: Request,
) -> anyhow::Result<(SessionId, TurnId)> {
    if request.is_remote {
        // Without a second try: a server that was never there is a mistake.
        agent.list_agents().await?;
    }
    // The same key for every try, so that the server does the work only once.
    let new_key = || RequestKey(Uuid::new_v4().to_string());
    let session = match request.session {
        Some(session) => session,
        None => {
            let opts = SessionOpts {
                cwd: request.cwd,
                ..SessionOpts::new(AgentId::new("default"))
            };
            let key = new_key();
            let make = || agent.create_session(opts.clone(), key.clone());
            let made = again(Some(PATIENCE), make).await;
            if made == Err(AgentError::NoDirectory) {
                bail!("this server has no default directory: name one with `--cwd`");
            }
            made.context("cannot make a session")?
        }
    };
    let mut input = UserInput::new(request.prompt);
    for file in &request.images {
        let bytes = std::fs::read(file);
        let bytes = bytes.with_context(|| format!("cannot read {}", file.display()))?;
        // The agent finds the kind of the picture in its bytes.
        input.images.push(Image {
            media_type: String::new(),
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
        });
    }
    let key = new_key();
    // This command shows one turn, so it does not wait behind another one.
    let busy = WhenBusy::Reject;
    let send = || agent.prompt(session.clone(), input.clone(), key.clone(), busy);
    let sent = again(Some(PATIENCE), send).await;
    match sent.context("cannot send the prompt")? {
        Prompted::Turn(turn) => Ok((session, turn)),
        Prompted::Queued(_) => bail!("the session runs another turn"),
    }
}

/// Tries again while there is no connection to the server. `call` must be safe to
/// repeat. `None` has no end.
async fn again<T, F>(
    patience: Option<Duration>,
    mut call: impl FnMut() -> F,
) -> Result<T, AgentError>
where
    F: Future<Output = Result<T, AgentError>>,
{
    let mut since = None;
    loop {
        let result = call().await;
        let Err(AgentError::Transport(_)) = result else {
            return result;
        };
        let since = *since.get_or_insert_with(Instant::now);
        if patience.is_some_and(|patience| since.elapsed() > patience) {
            return result;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Says when the connection is lost and when it is back.
fn report_link(ctx: &Context) -> anyhow::Result<()> {
    let mut is_down = false;
    let (changes, mut changed) = mpsc::unbounded_channel();
    ctx.on::<LinkChanged>(move |change| {
        let _ = changes.send(change);
        async { Ok(()) }
    })?;
    ctx.spawn(async move {
        while let Some(change) = changed.recv().await {
            // The line before it can be a part of the reply.
            match &change.state {
                LinkState::Connected if !is_down => {}
                LinkState::Connected => print::note("\nconnected again"),
                LinkState::Reconnecting { error, .. } => {
                    print::note(&format!("\n{error}. Trying again"));
                }
                LinkState::Incompatible { client, server } => print::note(&format!(
                    "\nthe server now speaks version {server} of the protocol, and this mh \
                     version {client}"
                )),
            }
            is_down = change.state != LinkState::Connected;
        }
    })?;
    Ok(())
}

/// Prints the turn. Returns whether it was completed.
async fn follow(
    ctx: &Context,
    agent: &Arc<dyn AgentService>,
    session: SessionId,
    turn: TurnId,
) -> anyhow::Result<bool> {
    let subscribe = || agent.subscribe(session.clone(), None);
    let mut events = again(Some(PATIENCE), subscribe).await?;
    let mut printer = Printer::new(turn.clone());
    while let Some(item) = events.next().await {
        if matches!(item, SessionItem::Reset) {
            bail!("the server lost the newest events of the session");
        }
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
                        // The turn waits for it as long as the server lives.
                        let respond =
                            || agent.respond(session.clone(), approval.clone(), answer.clone());
                        if let Err(error) = again(None, respond).await {
                            print::error(&error.to_string());
                        }
                    })?;
                }
                SessionEvent::QuestionAsked {
                    question,
                    turn: of_turn,
                    ask,
                } if *of_turn == turn => {
                    printer.end();
                    let (agent, stop) = (agent.clone(), ctx.cancel_token());
                    let (session, question, ask) = (session.clone(), question.clone(), ask.clone());
                    // Not here: the turn can end while the user thinks.
                    ctx.spawn(async move {
                        let reply = tokio::select! {
                            reply = ask_user(ask) => reply,
                            () = stop.cancelled() => return,
                        };
                        let answer =
                            || agent.answer(session.clone(), question.clone(), reply.clone());
                        if let Err(error) = again(None, answer).await {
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
        return Answer::reject();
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
        Ok(Ok(line)) if is_yes(&line) => Answer::approve(),
        _ => Answer::reject(),
    }
}

/// Shows a question of the agent with its options, and reads one line. Without a
/// terminal nobody can answer, so the agent decides by itself.
async fn ask_user(ask: Question) -> Reply {
    if !std::io::stdin().is_terminal() {
        print::note(&format!(
            "not asked, because stdin is not a terminal: {}",
            ask.text
        ));
        return Reply::Skipped;
    }
    let (send, line) = oneshot::channel();
    let shown = ask.clone();
    // Not a thread of tokio: mh could not stop before the user pressed a key.
    std::thread::spawn(move || {
        // What was typed before is no answer to a question that nobody had seen.
        let _ = tcflush(std::io::stdin(), QueueSelector::IFlush);
        print::note(&format!("? {}", shown.text));
        for (at, option) in shown.options.iter().enumerate() {
            let about = option.description.as_deref().unwrap_or_default();
            print::note(&format!("  {}. {} {about}", at + 1, option.label));
        }
        let hint = match (shown.options.is_empty(), shown.multiple) {
            (true, _) => "Your answer, or nothing to let the agent decide: ",
            (false, false) => "A number, your own words, or nothing to let the agent decide: ",
            (false, true) => "Numbers with spaces, your own words, or nothing: ",
        };
        print::prompt(hint);
        let mut line = String::new();
        let read = std::io::stdin().read_line(&mut line);
        let _ = send.send(read.map(|_| line));
    });
    match line.await {
        Ok(Ok(line)) => reply_of(&ask, &line),
        _ => Reply::Skipped,
    }
}

/// What a line of the user means for a question: the numbers of options when it has
/// only those, and the line itself in every other case.
fn reply_of(ask: &Question, line: &str) -> Reply {
    let line = line.trim();
    if line.is_empty() {
        return Reply::Skipped;
    }
    let numbers: Option<Vec<usize>> = line
        .split_whitespace()
        .map(|word| word.parse::<usize>().ok()?.checked_sub(1))
        .collect();
    match numbers.map(Reply::Options) {
        Some(reply) if ask.check(&reply).is_ok() => reply,
        _ => Reply::Text(line.to_string()),
    }
}

fn is_yes(line: &str) -> bool {
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

#[cfg(test)]
mod tests {
    use contract_agent::QuestionOption;

    use super::*;

    #[test]
    fn a_line_as_a_reply() {
        let option = |label: &str| QuestionOption {
            label: label.to_string(),
            description: None,
        };
        let mut ask = Question {
            text: "Which one?".to_string(),
            options: vec![option("red"), option("blue")],
            multiple: false,
        };
        assert_eq!(reply_of(&ask, "2\n"), Reply::Options(vec![1]));
        assert_eq!(reply_of(&ask, "\n"), Reply::Skipped);
        // Not an option of this question, so it is what the user wrote.
        assert_eq!(reply_of(&ask, "3"), Reply::Text("3".to_string()));
        assert_eq!(reply_of(&ask, "0"), Reply::Text("0".to_string()));
        assert_eq!(reply_of(&ask, "1 2"), Reply::Text("1 2".to_string()));
        assert_eq!(
            reply_of(&ask, " green \n"),
            Reply::Text("green".to_string())
        );
        ask.multiple = true;
        assert_eq!(reply_of(&ask, "2 1"), Reply::Options(vec![1, 0]));
    }
}
