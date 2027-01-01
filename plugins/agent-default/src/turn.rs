//! The agent loop, and the end of a turn.

use std::any::Any;
use std::collections::HashSet;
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
use contract_tools::{ProgressSink, ToolCall, ToolCx, ToolOutput, available_to};
use futures_util::stream::FuturesUnordered;
use futures_util::{FutureExt as _, StreamExt as _};
use mh_core::CancellationToken;
use serde_json::Value;

use crate::service::{Agent, Service, internal};
use crate::session::{ApprovalState, QuestionState, Session, decode};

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
    pub async fn run(&self, turn: Turn) {
        let session = turn.session.clone();
        let wants_title = self.wants_title(&session);
        let mut next = self.run_one(&turn).await;
        let rest = async {
            while let Some(turn) = next {
                next = self.run_one(&turn).await;
            }
        };
        // The title of a new session is written while the next turn can already run.
        match wants_title {
            true => drop(tokio::join!(self.write_title(&session), rest)),
            false => rest.await,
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

    /// What the model gets of the session: from its newest summary on.
    async fn history(&self, turn: &Turn) -> Result<Vec<Message>, Stop> {
        let events = read_log(&*self.store, &turn.session.id, 0).await;
        Ok(crate::compact::history(&events.map_err(failed)?))
    }

    async fn write(&self, turn: &Turn, event: SessionEvent) -> Result<(), Stop> {
        let _log = turn.session.log.lock().await;
        self.append(&turn.session, &[event]).await.map_err(failed)?;
        Ok(())
    }

    async fn steps(&self, turn: &Turn) -> Result<(), Stop> {
        let session = &turn.session;
        let mut history = self.history(turn).await?;
        for reply in 0.. {
            // The call before this one took most of the context. The next one starts
            // from a summary, when a model can write one.
            if self.is_full(session, &turn.model).await {
                session.data().context = 0;
                let summary = turn.unless_cancelled(self.summary(session, &turn.model));
                match summary.await? {
                    Ok(Some(compacted)) => {
                        self.write(turn, compacted).await?;
                        history = self.history(turn).await?;
                    }
                    Ok(None) => {}
                    // The turn goes on with all of it. When that is too much, the
                    // provider says so.
                    Err(error) => tracing::warn!(session = %session.id, %error, "no summary"),
                }
            }
            let steers = self.take_steers(turn).await?;
            history.extend(steers.iter().filter_map(message));
            let content = self.reply(turn, reply, &history).await?;
            history.extend(message(&content));
            let SessionEvent::AssistantMessage { content, .. } = content else {
                unreachable!("`reply` returns an `AssistantMessage`");
            };
            let calls = content.into_iter().filter_map(|block| match block {
                Block::ToolCall {
                    id,
                    name,
                    arguments,
                } => Some((id, name, arguments)),
                _ => None,
            });
            let mut calls = calls.peekable();
            let called = calls.peek().is_some();
            let tools = self.tools.list(&turn.agent.def.tools).into_iter();
            let together: HashSet<String> = tools
                .filter(|tool| tool.concurrent)
                .map(|tool| tool.name)
                .collect();
            while let Some(first) = calls.next() {
                // The calls run one after the other, in the order of the reply. Only
                // calls of tools that say so, and that are next to each other, run at
                // the same time. Their results are written as they come.
                let mut group = vec![first];
                while together.contains(&group[0].1)
                    && let Some(next) = calls.next_if(|next| together.contains(&next.1))
                {
                    group.push(next);
                }
                let mut running: FuturesUnordered<_> = group
                    .into_iter()
                    .map(|(id, name, arguments)| async move {
                        let output = match parse(&arguments) {
                            Ok(arguments) => {
                                let call = ToolCall {
                                    id: id.clone(),
                                    name,
                                    arguments,
                                };
                                self.call_tool(turn, call).await
                            }
                            Err(error) => Ok(ToolOutput::error(error)),
                        };
                        (id, output)
                    })
                    .collect();
                while let Some((id, output)) = running.next().await {
                    let result = SessionEvent::ToolResult {
                        turn: turn.id.clone(),
                        call: id,
                        output: output?,
                    };
                    history.extend(message(&result));
                    self.write(turn, result).await?;
                }
            }
            if !called {
                return Ok(());
            }
        }
        unreachable!("a turn does not have 2^32 replies")
    }

    /// Takes the pictures out that the model of this turn cannot see, and says so in
    /// their place. The session can have had another model when they came. A model
    /// that gets a picture which it does not take can fail, or answer with nothing.
    pub async fn keep_seen_pictures(&self, messages: &mut [Message], model: &ModelId) {
        let has_pictures = |message: &Message| match message {
            Message::User { images, .. } => !images.is_empty(),
            _ => false,
        };
        if !messages.iter().any(has_pictures) {
            return;
        }
        let models = self.llm.models().await;
        let taken = models.into_iter().find(|listed| listed.id == *model);
        let taken = taken.and_then(|listed| listed.images).unwrap_or_default();
        for message in messages {
            let Message::User { text, images } = message else {
                continue;
            };
            let before = images.len();
            images.retain(|image| taken.contains(&image.media_type));
            match before - images.len() {
                0 => {}
                1 => text.push_str("\n(A picture was here. This model cannot see it.)"),
                n => {
                    let note = format!("\n({n} pictures were here. This model cannot see them.)");
                    text.push_str(&note);
                }
            }
        }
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
            cwd: session.cwd.clone(),
            mode: session.data().mode,
            messages: history.to_vec(),
        };
        let build = turn.unless_cancelled(self.ctx.emit(build)).await?;
        let mut messages = build.map_err(failed)?.messages;
        self.keep_seen_pictures(&mut messages, &turn.model).await;
        let def = &turn.agent.def;
        let tools = self.tools.list(&def.tools).into_iter();
        let request = LlmRequest {
            session: session.id.clone(),
            model: turn.model.clone(),
            system: def.system_prompt.clone(),
            messages,
            allow_web_search: def.tools.allows("web_search"),
            tools: tools
                .filter(|tool| available_to(&def.id, &tool.name, false))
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
                phases: Vec::new(),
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
        session.data().context = usage.input;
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
            if let Some(shown) = session.data().reply.as_ref()
                && shown.text.starts_with(&finished)
            {
                content.extend(partial_text(shown, finished.len()));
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
                content: partial_text(&partial, 0).collect(),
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
        // The same for a question. Its `Skipped` is in `events`, but the one who asked
        // must not take that for a reply of the user.
        let is_answered = |state: &QuestionState| matches!(state, QuestionState::Answered(_));
        session.data().questions.retain(|_, s| is_answered(s));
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
    let live = apply_event(reply, &mut data.reasoned, event);
    // An error means that nobody watches.
    let _ = session.live.send(live);
}

fn apply_event(reply: &mut ReplySnapshot, reasoned: &mut u64, event: LlmEvent) -> LiveEvent {
    match event {
        LlmEvent::WebSearch { id, status, query } => LiveEvent::WebSearch {
            turn: reply.turn.clone(),
            reply: reply.reply,
            attempt: reply.attempt,
            id,
            status,
            query,
        },
        LlmEvent::Text(text) => append_text(reply, text, None),
        LlmEvent::PhasedText { text, phase } => append_text(reply, text, Some(phase)),
        LlmEvent::Reasoning(text) => {
            let offset = *reasoned;
            *reasoned += text.len() as u64;
            LiveEvent::ReasoningDelta {
                turn: reply.turn.clone(),
                reply: reply.reply,
                attempt: reply.attempt,
                offset,
                text,
            }
        }
        // The clients drop what they have of the attempt before.
        LlmEvent::Retry { error, wait } => {
            reply.attempt += 1;
            reply.text.clear();
            reply.phases.clear();
            *reasoned = 0;
            LiveEvent::Retrying {
                turn: reply.turn.clone(),
                reply: reply.reply,
                attempt: reply.attempt,
                error,
                wait_ms: wait.as_millis().try_into().unwrap_or(u64::MAX),
            }
        }
    }
}

fn append_text(reply: &mut ReplySnapshot, text: String, phase: Option<String>) -> LiveEvent {
    let offset = reply.text.len() as u64;
    if !text.is_empty() && reply.phases.last().and_then(|(_, p)| p.as_ref()) != phase.as_ref() {
        reply.phases.push((offset, phase.clone()));
    }
    reply.text.push_str(&text);
    LiveEvent::AssistantDelta {
        turn: reply.turn.clone(),
        reply: reply.reply,
        attempt: reply.attempt,
        offset,
        text,
        phase,
    }
}

/// Preserve phases even when the provider never finishes the message item.
fn partial_text(reply: &ReplySnapshot, skip: usize) -> impl Iterator<Item = Block> {
    reply.runs().filter_map(move |(offset, text, phase)| {
        let text = text.get(skip.saturating_sub(offset)..)?;
        (!text.is_empty()).then(|| Block::Text {
            text: text.to_owned(),
            phase: phase.map(str::to_owned),
        })
    })
}

/// The outcome of a turn whose process died.
fn interrupted() -> TurnOutcome {
    TurnOutcome::Failed {
        reason: "mh stopped before the turn ended".to_string(),
    }
}

pub fn text_in(block: &Block) -> Option<&str> {
    match block {
        Block::Text { text, .. } => Some(text),
        _ => None,
    }
}

/// What the model sees of an event.
pub fn message(event: &SessionEvent) -> Option<Message> {
    match event {
        SessionEvent::UserMessage { input, .. } => Some(Message::User {
            text: input.text.clone(),
            images: input.images.clone(),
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
    let mut questions = Vec::new();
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
            SessionEvent::QuestionAsked { question, .. } => questions.push(question),
            SessionEvent::QuestionAnswered { question, .. } => {
                questions.retain(|q| *q != question);
            }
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
    // Nobody answered, and the turn is over: the agent had to go on by itself.
    let questions = questions
        .into_iter()
        .map(|id| SessionEvent::QuestionAnswered {
            question: id.clone(),
            reply: contract_agent::Reply::Skipped,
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
    let answers = approvals.chain(questions);
    answers.chain(children).chain(results).collect()
}

fn text_of(panic: &(dyn Any + Send)) -> &str {
    let text = panic.downcast_ref::<&str>().copied();
    text.or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("without a message")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phases_mark_the_first_final_answer_byte_per_attempt() {
        let mut reply = ReplySnapshot {
            turn: TurnId::new("turn"),
            reply: 0,
            attempt: 0,
            text: String::new(),
            phases: Vec::new(),
        };
        let mut reasoned = 0;
        let phased = |text: &str, phase: &str| LlmEvent::PhasedText {
            text: text.into(),
            phase: phase.into(),
        };
        let event = apply_event(&mut reply, &mut reasoned, phased("…", "commentary"));
        assert!(
            matches!(event, LiveEvent::AssistantDelta { phase: Some(p), .. } if p == "commentary")
        );
        assert_eq!(reply.phases.len(), 1);
        let event = apply_event(&mut reply, &mut reasoned, phased("Y", "final_answer"));
        assert!(
            matches!(event, LiveEvent::AssistantDelta { offset: 3, phase: Some(p), .. } if p == "final_answer")
        );
        apply_event(&mut reply, &mut reasoned, phased("es", "final_answer"));
        assert_eq!(reply.text, "…Yes");
        assert_eq!(
            reply.runs().collect::<Vec<_>>(),
            [
                (0, "…", Some("commentary")),
                (3, "Yes", Some("final_answer"))
            ]
        );
        assert_eq!(
            partial_text(&reply, 3).collect::<Vec<_>>(),
            [Block::Text {
                text: "Yes".into(),
                phase: Some("final_answer".into())
            }]
        );

        apply_event(
            &mut reply,
            &mut reasoned,
            LlmEvent::Retry {
                error: "busy".into(),
                wait: std::time::Duration::ZERO,
            },
        );
        assert!(reply.phases.is_empty());
        let event = apply_event(&mut reply, &mut reasoned, LlmEvent::Text("ok".into()));
        assert!(matches!(
            event,
            LiveEvent::AssistantDelta {
                attempt: 1,
                offset: 0,
                phase: None,
                ..
            }
        ));
        let wire = serde_json::to_value(&event).unwrap();
        assert!(wire["assistant_delta"].get("phase").is_none());
        assert_eq!(serde_json::from_value::<LiveEvent>(wire).unwrap(), event);
        let wire = serde_json::to_value(&reply).unwrap();
        assert!(wire.get("phases").is_none());
        assert_eq!(
            serde_json::from_value::<ReplySnapshot>(wire).unwrap(),
            reply
        );
    }
}
