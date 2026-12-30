//! The agent loop, and the end of a turn.

use std::any::Any;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use contract_agent::{
    Answer, ContextBuild, LiveEvent, Message, ModelId, ReplySnapshot, Result, Seq, SessionEvent,
    SessionId, SubsessionOutcome, TurnId, TurnOutcome, Usage,
};
use contract_llm::{Block, LlmEvent, LlmRequest, LlmSink, Reply, StopReason, ToolSpec};
use contract_tools::{ProgressSink, ToolCall, ToolCx, ToolOutput};
use futures_util::FutureExt as _;
use mh_core::CancellationToken;
use serde_json::Value;

use crate::service::{Agent, Service, internal};
use crate::session::{ApprovalState, Session, decode};

/// How many events one read of the log returns.
const PAGE: u32 = 500;
/// How long to wait before the end of a turn is written again after a failure.
const WRITE_AGAIN: Duration = Duration::from_secs(5);

pub struct Turn {
    pub id: TurnId,
    pub session: Arc<Session>,
    pub agent: Agent,
    pub model: ModelId,
    pub cancel: CancellationToken,
}

/// Why a turn ends before the model is done.
enum Stop {
    Cancelled,
    Failed(String),
}

fn failed(error: impl std::fmt::Display) -> Stop {
    Stop::Failed(error.to_string())
}

impl Turn {
    /// Runs something that can be dropped at any point. A write to the log cannot.
    async fn unless_cancelled<T>(&self, work: impl Future<Output = T>) -> Result<T, Stop> {
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => Err(Stop::Cancelled),
            () = self.agent.gone.cancelled() => Err(Stop::Cancelled),
            result = work => Ok(result),
        }
    }
}

impl Service {
    /// Runs a turn that is already in the log, up to its `TurnEnded`.
    pub async fn run(&self, turn: Turn) {
        let steps = AssertUnwindSafe(self.steps(&turn)).catch_unwind().await;
        let outcome = match steps {
            Ok(Ok(())) => TurnOutcome::Completed,
            Ok(Err(Stop::Failed(reason))) => TurnOutcome::Failed { reason },
            Ok(Err(Stop::Cancelled)) => TurnOutcome::Cancelled {
                reason: self.why_cancelled(&turn),
            },
            Err(panic) => TurnOutcome::Failed {
                reason: format!("a plugin panicked: {}", text_of(&*panic)),
            },
        };

        // The children end first. Their tokens hang below this one.
        turn.cancel.cancel();
        for child in self.sessions() {
            if child.parent.as_ref().is_some_and(|p| p.turn == turn.id) {
                let _ = child.busy.subscribe().wait_for(|busy| !busy).await;
            }
        }
        while let Err(error) = self.finish(&turn.session, outcome.clone()).await {
            tracing::error!(turn = %turn.id, %error, "cannot write the end of a turn");
            let stopping = self.ctx.cancel_token();
            tokio::select! {
                () = tokio::time::sleep(WRITE_AGAIN) => {}
                // The next start writes it.
                () = stopping.cancelled() => return,
            }
        }
    }

    fn why_cancelled(&self, turn: &Turn) -> String {
        let data = turn.session.data();
        let said = data.running.as_ref().and_then(|r| r.reason.clone());
        said.unwrap_or_else(|| {
            let why = if self.ctx.cancel_token().is_cancelled() {
                "mh stopped"
            } else if turn.agent.gone.is_cancelled() {
                "the plugin of the agent definition stopped"
            } else {
                "the turn that opened this session ended"
            };
            why.to_string()
        })
    }

    async fn write(&self, turn: &Turn, event: SessionEvent) -> Result<(), Stop> {
        let _log = turn.session.log.lock().await;
        self.append(&turn.session, &[event]).await.map_err(failed)?;
        Ok(())
    }

    async fn steps(&self, turn: &Turn) -> Result<(), Stop> {
        let session = &turn.session;
        let events = self.read_from(&session.id, 0).await.map_err(failed)?;
        let mut history: Vec<Message> = events.iter().filter_map(message).collect();
        for reply in 0.. {
            let content = self.reply(turn, reply, &history).await?;
            history.extend(message(&content));
            let SessionEvent::AssistantMessage { content, .. } = content else {
                unreachable!("`reply` returns an `AssistantMessage`");
            };
            let mut called = false;
            for block in content {
                let Block::ToolCall {
                    id,
                    name,
                    arguments,
                } = block
                else {
                    continue;
                };
                called = true;
                let output = match parse(&arguments) {
                    Ok(arguments) => {
                        let call = ToolCall {
                            id: id.clone(),
                            name,
                            arguments,
                        };
                        self.call_tool(turn, call).await?
                    }
                    Err(error) => ToolOutput::error(error),
                };
                let result = SessionEvent::ToolResult {
                    turn: turn.id.clone(),
                    call: id,
                    output,
                };
                history.extend(message(&result));
                self.write(turn, result).await?;
            }
            if !called {
                return Ok(());
            }
        }
        unreachable!("a turn does not have 2^32 replies")
    }

    /// Asks the model for one reply and writes it.
    async fn reply(
        &self,
        turn: &Turn,
        reply: u32,
        history: &[Message],
    ) -> Result<SessionEvent, Stop> {
        let session = &turn.session;
        let build = ContextBuild {
            session: session.id.clone(),
            agent: session.agent.clone(),
            turn: turn.id.clone(),
            messages: history.to_vec(),
        };
        let build = turn.unless_cancelled(self.ctx.emit(build)).await?;
        let messages = build.map_err(failed)?.messages;
        let def = &turn.agent.def;
        let tools = self.tools.list(&def.tools).into_iter();
        let request = LlmRequest {
            session: session.id.clone(),
            model: turn.model.clone(),
            system: def.system_prompt.clone(),
            messages,
            tools: tools
                .map(|tool| ToolSpec {
                    name: tool.name,
                    description: tool.description,
                    parameters: tool.parameters,
                })
                .collect(),
        };

        session.data().reply = Some(ReplySnapshot {
            turn: turn.id.clone(),
            reply,
            attempt: 0,
            text: String::new(),
        });
        let sink = {
            let (session, of_turn) = (session.clone(), turn.id.clone());
            LlmSink::new(move |event| show(&session, &of_turn, reply, event))
        };
        let result = turn.unless_cancelled(self.llm.call(request, sink)).await?;
        let Reply {
            origin,
            mut content,
            stop,
            usage,
        } = result.map_err(failed)?;
        let cut = match stop {
            StopReason::Done => None,
            StopReason::MaxTokens => {
                Some("the reply was cut at the limit of output tokens".to_string())
            }
            StopReason::Other(why) => Some(format!("the provider cut the reply: {why}")),
        };
        if cut.is_some() {
            content.retain(|block| matches!(block, Block::Text { text, .. } if !text.is_empty()));
            // Not every provider finishes the text item of a reply that it cuts.
            let finished: String = content.iter().filter_map(text_in).collect();
            let shown = session.data().reply.as_ref().map(|r| r.text.clone());
            let shown = shown.unwrap_or_default();
            if let Some(rest) = shown.strip_prefix(&finished).filter(|t| !t.is_empty()) {
                content.push(Block::Text {
                    text: rest.to_string(),
                    phase: None,
                });
            }
        }
        let message = SessionEvent::AssistantMessage {
            turn: turn.id.clone(),
            reply,
            origin: Some(origin),
            content,
            usage,
            incomplete: cut.is_some(),
        };
        self.write(turn, message.clone()).await?;
        match cut {
            None => Ok(message),
            Some(why) => Err(Stop::Failed(why)),
        }
    }

    async fn call_tool(&self, turn: &Turn, call: ToolCall) -> Result<ToolOutput, Stop> {
        let session = turn.session.clone();
        let (id, of_turn) = (call.id.clone(), turn.id.clone());
        let progress = move |text| {
            // With the lock, like all live events.
            let _data = session.data();
            let _ = session.live.send(LiveEvent::ToolProgress {
                turn: of_turn.clone(),
                call: id.clone(),
                text,
            });
        };
        let cx = ToolCx {
            session: turn.session.id.clone(),
            agent: turn.session.agent.clone(),
            turn: turn.id.clone(),
            cwd: turn.session.cwd.clone(),
            allowed: turn.agent.def.tools.clone(),
            cancel: turn.cancel.clone(),
            progress: ProgressSink::new(progress),
            parent: None,
        };
        match turn.unless_cancelled(self.tools.call(call, cx)).await? {
            Ok(output) => Ok(output),
            Err(error) if error.is_for_the_model() => Ok(ToolOutput::error(error.to_string())),
            // It must not look like a rejection by the user.
            Err(error) => Err(failed(error)),
        }
    }

    async fn read_from(&self, session: &SessionId, mut after: Seq) -> Result<Vec<SessionEvent>> {
        let mut events = Vec::new();
        loop {
            let page = self.store.read(session, after, PAGE).await;
            let page = page.map_err(internal)?;
            let Some(last) = page.last() else {
                return Ok(events);
            };
            after = last.seq;
            events.extend(page.into_iter().filter_map(decode));
        }
    }

    /// Writes the end of the open turn, and before it everything that the log needs to
    /// be complete. After a crash this is the only thing that is left to do.
    async fn finish(&self, session: &Session, outcome: TurnOutcome) -> Result<()> {
        let _log = session.log.lock().await;
        let Some((turn, started)) = session.data().open_turn.clone() else {
            return Ok(());
        };
        let mut events = self.read_from(&session.id, started).await?;
        let known = events.len();

        // The reply that was interrupted.
        let partial = session.data().reply.clone();
        if let Some(partial) = partial.filter(|p| !p.text.is_empty()) {
            events.push(SessionEvent::AssistantMessage {
                turn: turn.clone(),
                reply: partial.reply,
                origin: None,
                content: vec![Block::Text {
                    text: partial.text,
                    phase: None,
                }],
                usage: Usage::default(),
                incomplete: true,
            });
        }
        let outcome_of = |child: &SessionId| {
            let child = self.session(child).ok()?;
            let data = child.data();
            // Only when the repair of the child failed.
            let last = match data.open_turn {
                Some(_) => Some(interrupted()),
                None => data.last_outcome.clone(),
            };
            last.map(SubsessionOutcome::Turn)
        };
        let missing = missing(&events, &turn, outcome_of);
        events.extend(missing);
        let usage = events.iter().filter_map(|event| match event {
            SessionEvent::AssistantMessage { usage, .. } => Some(*usage),
            _ => None,
        });
        events.push(SessionEvent::TurnEnded {
            turn,
            outcome,
            usage: usage.reduce(Usage::plus).unwrap_or_default(),
        });
        // Who still waits for an answer gets an error: the user did not reject anything.
        let is_resolved = |state: &ApprovalState| matches!(state, ApprovalState::Resolved(_));
        session.data().approvals.retain(|_, s| is_resolved(s));
        self.append(session, &events[known..]).await?;
        session.data().running = None;
        session.busy.send_replace(false);
        self.changed(&session.id);
        Ok(())
    }

    /// Ends the turns that were running when the last process died.
    pub async fn repair(&self) {
        let mut open: Vec<_> = self.sessions();
        open.retain(|session| session.data().open_turn.is_some());
        // The children first: the parent writes down how they ended.
        open.sort_by_key(|session| std::cmp::Reverse(self.depth(session)));
        for session in open {
            tracing::warn!(session = %session.id, "ends a turn that was interrupted");
            // The other sessions can still be used.
            if let Err(error) = self.finish(&session, interrupted()).await {
                tracing::error!(session = %session.id, %error, "cannot end the turn");
            }
        }
    }

    fn depth(&self, session: &Session) -> usize {
        let above = |parent: Arc<Session>| {
            let next = parent.parent.as_ref()?;
            self.session(&next.session).ok()
        };
        let first = session.parent.as_ref();
        let first = first.and_then(|parent| self.session(&parent.session).ok());
        std::iter::successors(first, |s| above(s.clone())).count()
    }
}

/// Text for the subscribers, and for the snapshot of later ones.
/// A call that was cancelled can still send something for a moment.
fn show(session: &Session, of_turn: &TurnId, of_reply: u32, event: LlmEvent) {
    let mut data = session.data();
    let Some(reply) = data
        .reply
        .as_mut()
        .filter(|r| r.turn == *of_turn && r.reply == of_reply)
    else {
        return;
    };
    let (offset, text) = match event {
        LlmEvent::Text(text) => {
            let offset = reply.text.len() as u64;
            reply.text.push_str(&text);
            (offset, text)
        }
        LlmEvent::Retry { .. } => {
            reply.attempt += 1;
            reply.text.clear();
            // Tells the clients to drop the text of the attempt before.
            (0, String::new())
        }
    };
    // An error means that nobody watches.
    let _ = session.live.send(LiveEvent::AssistantDelta {
        turn: reply.turn.clone(),
        reply: reply.reply,
        attempt: reply.attempt,
        offset,
        text,
    });
}

/// The outcome of a turn whose process died.
fn interrupted() -> TurnOutcome {
    TurnOutcome::Failed {
        reason: "mh stopped before the turn ended".to_string(),
    }
}

fn text_in(block: &Block) -> Option<&str> {
    match block {
        Block::Text { text, .. } => Some(text),
        _ => None,
    }
}

/// What the model sees of an event.
fn message(event: &SessionEvent) -> Option<Message> {
    match event {
        SessionEvent::UserMessage { input } => Some(Message::User {
            text: input.text.clone(),
        }),
        SessionEvent::AssistantMessage {
            origin, content, ..
        } if !content.is_empty() => Some(Message::Assistant {
            origin: origin.clone(),
            content: content.clone(),
        }),
        SessionEvent::ToolResult { call, output, .. } => Some(Message::ToolResult {
            call: call.clone(),
            content: output.content.clone(),
            is_error: output.is_error,
        }),
        _ => None,
    }
}

/// The deepest nesting of the arguments of a tool. The log cannot take any depth.
const MAX_DEPTH: usize = 64;

/// Some models write nothing when a tool has no arguments.
fn parse(arguments: &str) -> Result<Value, String> {
    fn depth(value: &Value) -> usize {
        match value {
            Value::Array(items) => 1 + items.iter().map(depth).max().unwrap_or(0),
            Value::Object(fields) => 1 + fields.values().map(depth).max().unwrap_or(0),
            _ => 0,
        }
    }
    if arguments.trim().is_empty() {
        return Ok(serde_json::json!({}));
    }
    let value = serde_json::from_str(arguments)
        .map_err(|e| format!("the arguments are not valid JSON: {e}"))?;
    if depth(&value) > MAX_DEPTH {
        return Err("the arguments are nested too deeply".to_string());
    }
    Ok(value)
}

/// The events that a turn still needs before its `TurnEnded`.
fn missing(
    events: &[SessionEvent],
    turn: &TurnId,
    outcome_of: impl Fn(&SessionId) -> Option<SubsessionOutcome>,
) -> Vec<SessionEvent> {
    // Models can use an id again, so a result belongs to the first open call.
    let mut calls = Vec::new();
    let mut approvals = Vec::new();
    let mut children = Vec::new();
    for event in events {
        match event {
            SessionEvent::AssistantMessage { content, .. } => {
                calls.extend(content.iter().filter_map(|block| match block {
                    Block::ToolCall { id, .. } => Some(id),
                    _ => None,
                }));
            }
            SessionEvent::ToolResult { call, .. } => {
                if let Some(at) = calls.iter().position(|id| *id == call) {
                    calls.remove(at);
                }
            }
            SessionEvent::ApprovalRequested { approval, .. } => approvals.push(approval),
            SessionEvent::ApprovalResolved { approval, .. } => approvals.retain(|a| *a != approval),
            SessionEvent::ChildSessionStarted { session, .. } => children.push(session),
            SessionEvent::ChildSessionEnded { session, .. } => children.retain(|c| *c != session),
            _ => {}
        }
    }
    let approvals = approvals
        .into_iter()
        .map(|id| SessionEvent::ApprovalResolved {
            approval: id.clone(),
            answer: Answer::Reject,
        });
    let children = children
        .into_iter()
        .map(|id| SessionEvent::ChildSessionEnded {
            session: id.clone(),
            outcome: outcome_of(id).unwrap_or(SubsessionOutcome::Unused),
        });
    // The calls run one after another, so only the first one can have begun.
    let results = calls.into_iter().enumerate().map(|(i, id)| {
        let text = match i {
            0 => "The turn ended before this call was done. It can have had an effect.",
            _ => "The turn ended before this call began.",
        };
        SessionEvent::ToolResult {
            turn: turn.clone(),
            call: id.clone(),
            output: ToolOutput::error(text),
        }
    });
    approvals.chain(children).chain(results).collect()
}

fn text_of(panic: &(dyn Any + Send)) -> &str {
    let text = panic.downcast_ref::<&str>().copied();
    text.or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("without a message")
}
