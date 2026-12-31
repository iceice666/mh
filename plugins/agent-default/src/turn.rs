//! The agent loop, and the end of a turn.

use std::any::Any;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use contract_agent::{
    Answer, ContextBuild, Effort, LiveEvent, Message, ModelId, Outcome, QueueKind, ReplySnapshot,
    Result, Seq, SessionEvent, SessionId, SubsessionOutcome, TurnEnd, TurnId, TurnOutcome,
    UnqueueReason, Usage,
};
use contract_llm::{Block, LlmEvent, LlmRequest, LlmSink, Reply, StopReason, ToolSpec};
use contract_session::SessionStore;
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
    pub effort: Option<Effort>,
    pub cancel: CancellationToken,
}

/// The events of a session after `after`, with their `seq`. Those that this version
/// cannot read are left out.
pub async fn read_log(
    store: &dyn SessionStore,
    session: &SessionId,
    mut after: Seq,
) -> Result<Vec<(Seq, SessionEvent)>> {
    let mut events = Vec::new();
    loop {
        let page = store.read(session, after, PAGE).await.map_err(internal)?;
        let Some(last) = page.last() else {
            return Ok(events);
        };
        after = last.seq;
        let read = page.into_iter().filter_map(|stored| {
            let seq = stored.seq;
            Some((seq, decode(stored)?))
        });
        events.extend(read);
    }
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
    /// Runs a turn that is already in the log, up to its `TurnEnded`, and then the
    /// turns that the inputs in the queue start.
    pub async fn run(&self, mut turn: Turn) {
        while let Some(next) = self.run_one(&turn).await {
            turn = next;
        }
    }

    /// Returns the turn that follows this one, when its end started one.
    async fn run_one(&self, turn: &Turn) -> Option<Turn> {
        let steps = AssertUnwindSafe(self.steps(turn)).catch_unwind().await;
        let outcome = match steps {
            Ok(Ok(())) => TurnOutcome::Completed,
            Ok(Err(Stop::Failed(reason))) => TurnOutcome::Failed { reason },
            Ok(Err(Stop::Cancelled)) => TurnOutcome::Cancelled {
                reason: self.why_cancelled(turn),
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
        // Before the end is in the log: who sees it there asks for what the turn
        // changed, and the plugin that knows must have looked by then.
        let ended = TurnEnd {
            session: turn.session.id.clone(),
            turn: turn.id.clone(),
            outcome: Outcome::from(&outcome),
        };
        self.ctx.emit(ended).await;
        loop {
            let error = match self.finish(&turn.session, outcome.clone()).await {
                Ok(next) => return next,
                Err(error) => error,
            };
            // Nothing is left to end.
            if turn.session.deleted.is_cancelled() {
                return None;
            }
            tracing::error!(turn = %turn.id, %error, "cannot write the end of a turn");
            let stopping = self.ctx.cancel_token();
            tokio::select! {
                () = tokio::time::sleep(WRITE_AGAIN) => {}
                // The next start writes it.
                () = stopping.cancelled() => return None,
            }
        }
    }

    /// Puts the inputs that the user sent into this turn into the conversation.
    async fn take_steers(&self, turn: &Turn) -> Result<Vec<SessionEvent>, Stop> {
        let session = &turn.session;
        let _log = session.log.lock().await;
        let steers: Vec<SessionEvent> = {
            let data = session.data();
            let started = data.open_turn.as_ref().map_or(0, |(_, seq)| *seq);
            // One from an earlier turn waits for its own turn, like any other input.
            let of_turn = data
                .queue
                .iter()
                .filter(|waiting| waiting.how == QueueKind::Steer && waiting.seq > started);
            of_turn
                .map(|waiting| SessionEvent::UserMessage {
                    input: waiting.input.clone(),
                    queued: Some(waiting.id.clone()),
                })
                .collect()
        };
        if !steers.is_empty() {
            self.append(session, &steers).await.map_err(failed)?;
        }
        Ok(steers)
    }

    fn why_cancelled(&self, turn: &Turn) -> String {
        let data = turn.session.data();
        let said = data.running.as_ref().and_then(|r| r.reason.clone());
        said.unwrap_or_else(|| {
            let why = if self.ctx.stop_token().is_cancelled() {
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
            let steers = self.take_steers(turn).await?;
            history.extend(steers.iter().filter_map(message));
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
            effort: turn.effort.clone(),
        };

        {
            let mut data = session.data();
            data.reasoned = 0;
            data.reply = Some(ReplySnapshot {
                turn: turn.id.clone(),
                reply,
                attempt: 0,
                text: String::new(),
            });
        }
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
            policy: self.policy(&turn.session),
        };
        match turn.unless_cancelled(self.tools.call(call, cx)).await? {
            Ok(output) => Ok(output),
            Err(error) if error.is_for_the_model() => Ok(ToolOutput::error(error.to_string())),
            // It must not look like a rejection by the user.
            Err(error) => Err(failed(error)),
        }
    }

    async fn read_from(&self, session: &SessionId, after: Seq) -> Result<Vec<SessionEvent>> {
        let events = read_log(&*self.store, session, after).await?;
        Ok(events.into_iter().map(|(_, event)| event).collect())
    }

    /// Writes the end of the open turn, and before it everything that the log needs to
    /// be complete. After a crash this is the only thing that is left to do.
    ///
    /// When the turn is completed and an input waits, the same batch starts the next
    /// turn with it, and that turn is returned. So no moment is without a turn, and a
    /// process that dies in between leaves the input in neither place.
    async fn finish(&self, session: &Arc<Session>, outcome: TurnOutcome) -> Result<Option<Turn>> {
        let _log = session.log.lock().await;
        let Some((turn, started)) = session.data().open_turn.clone() else {
            return Ok(None);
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
        let usage = usage.reduce(Usage::plus).unwrap_or_default();
        let next = match outcome {
            TurnOutcome::Completed => self.next_turn(session),
            _ => None,
        };
        if next.is_none() {
            // Nothing starts a turn for them. The user decides whether to send them again.
            let waiting: Vec<_> = session.data().queue.iter().map(|w| w.id.clone()).collect();
            events.extend(
                waiting
                    .into_iter()
                    .map(|queued| SessionEvent::InputUnqueued {
                        queued,
                        reason: UnqueueReason::TurnStopped,
                    }),
            );
        }
        events.push(SessionEvent::TurnEnded {
            turn,
            outcome,
            usage,
        });
        let next = next.map(|(next, started)| {
            events.extend(started);
            next
        });
        // Who still waits for an answer gets an error: the user did not reject anything.
        let is_resolved = |state: &ApprovalState| matches!(state, ApprovalState::Resolved(_));
        session.data().approvals.retain(|_, s| is_resolved(s));
        self.append(session, &events[known..]).await?;
        match &next {
            Some(next) => self.turn_started(next),
            None => {
                session.data().running = None;
                session.busy.send_replace(false);
            }
        }
        self.changed(&session.id);
        Ok(next)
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

    pub fn depth(&self, session: &Session) -> usize {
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
    let data = &mut *data;
    let Some(reply) = data
        .reply
        .as_mut()
        .filter(|r| r.turn == *of_turn && r.reply == of_reply)
    else {
        return;
    };
    let (turn, reply_number) = (reply.turn.clone(), reply.reply);
    let live = match event {
        LlmEvent::Text(text) => {
            let offset = reply.text.len() as u64;
            reply.text.push_str(&text);
            LiveEvent::AssistantDelta {
                turn,
                reply: reply_number,
                attempt: reply.attempt,
                offset,
                text,
            }
        }
        LlmEvent::Reasoning(text) => {
            let offset = data.reasoned;
            data.reasoned += text.len() as u64;
            LiveEvent::ReasoningDelta {
                turn,
                reply: reply_number,
                attempt: reply.attempt,
                offset,
                text,
            }
        }
        // The clients drop what they have of the attempt before.
        LlmEvent::Retry { error, wait } => {
            reply.attempt += 1;
            reply.text.clear();
            data.reasoned = 0;
            LiveEvent::Retrying {
                turn,
                reply: reply_number,
                attempt: reply.attempt,
                error,
                wait_ms: wait.as_millis().try_into().unwrap_or(u64::MAX),
            }
        }
    };
    // An error means that nobody watches.
    let _ = session.live.send(live);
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
        SessionEvent::UserMessage { input, .. } => Some(Message::User {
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

/// Some models write nothing when a tool has no arguments.
fn parse(arguments: &str) -> Result<Value, String> {
    if arguments.trim().is_empty() {
        return Ok(serde_json::json!({}));
    }
    serde_json::from_str(arguments).map_err(|e| format!("the arguments are not valid JSON: {e}"))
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
            answer: Answer::reject(),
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
