//! Sessions from the list and decisions from their event logs. A new machine gets
//! a new list, new cursors and new request ids together.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use contract_agent::{
    AgentService, ApprovalId, Outcome, Question, QuestionId, Seq, SessionEvent, SessionId,
    SessionInfo, SessionItem, SessionListItem, SessionState, Timestamp, ToolCall, ToolCallId,
    TurnOutcome,
};
use contract_llm::Block;
use contract_ui::UiShell;
use futures_util::StreamExt as _;
use futures_util::stream::FuturesUnordered;
use mh_core::Context;
use tokio::sync::watch;
use tokio::time::{Instant, interval, sleep, timeout};

#[derive(Clone, Default)]
pub struct Snapshot {
    pub place: String,
    pub ready: bool,
    pub error: Option<String>,
    pub sessions: Vec<Arc<Session>>,
}

type Progress = Option<(usize, usize)>;

#[derive(Clone)]
pub struct Session {
    pub info: SessionInfo,
    pub requests: Vec<Request>,
    pub activity: String,
    pub progress: Progress,
    pub started: Option<Timestamp>,
    pub last_activity: Timestamp,
    pub summary: String,
    pub warning: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    Approval {
        id: ApprovalId,
        call: ToolCall,
        seq: Seq,
    },
    Question {
        id: QuestionId,
        ask: Question,
        seq: Seq,
    },
}

impl Request {
    pub fn seq(&self) -> Seq {
        match self {
            Self::Approval { seq, .. } | Self::Question { seq, .. } => *seq,
        }
    }

    pub fn key(&self) -> String {
        match self {
            Self::Approval { id, .. } => format!("approve-{id}"),
            Self::Question { id, .. } => format!("answer-{id}"),
        }
    }
}

pub fn start(
    ctx: &Context,
    agent: Arc<dyn AgentService>,
    shell: Arc<dyn UiShell>,
) -> mh_core::Result<watch::Receiver<Snapshot>> {
    let (send, rx) = watch::channel(Snapshot::default());
    let mut place = shell.place();
    let stop = ctx.cancel_token();
    ctx.spawn(async move {
        loop {
            let here = place.borrow_and_update().clone();
            send.send_replace(Snapshot {
                place: here.clone(),
                ..Snapshot::default()
            });
            tokio::select! {
                biased;
                () = stop.cancelled() => return,
                () = send.closed() => return,
                changed = place.changed() => if changed.is_err() { return; },
                () = follow(&agent, &here, &send) => return,
            }
        }
    })?;
    Ok(rx)
}

/// The list reports the sequence of each write. Read up to that sequence with a
/// few short subscriptions, so even a remote client with many sessions has room
/// for the streams of the conversation. Question and approval details come first.
async fn follow(agent: &Arc<dyn AgentService>, place: &str, send: &watch::Sender<Snapshot>) {
    loop {
        let error = match agent.watch_sessions().await {
            Ok(mut stream) => {
                let mut inbox = Inbox::default();
                let mut pending = FuturesUnordered::new();
                let mut paint = interval(Duration::from_millis(100));
                paint.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                let mut clock = interval(Duration::from_secs(30));
                clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                let mut ready = false;
                let mut dirty = false;
                loop {
                    tokio::select! {
                        item = stream.next() => {
                            match item {
                                Some(SessionListItem::Session(info)) => inbox.update(info),
                                Some(SessionListItem::Removed(id)) => inbox.remove(&id),
                                Some(SessionListItem::SnapshotEnd) => ready = true,
                                None => break,
                            }
                            dirty = true;
                        }
                        Some((id, turn)) = pending.next(), if !pending.is_empty() => {
                            inbox.loaded(&id, turn);
                            dirty = true;
                        }
                        _ = clock.tick() => dirty = true,
                        _ = paint.tick(), if dirty && ready => {
                            let sessions = inbox.snapshot(Timestamp::now());
                            for (id, seq, previous) in inbox.work(&sessions) {
                                pending.push(read(agent.clone(), id, seq, previous));
                            }
                            send.send_replace(Snapshot {
                                ready, sessions, place: place.to_owned(), error: None,
                            });
                            dirty = false;
                        }
                    }
                }
                "The session list disconnected. Reconnecting…".to_string()
            }
            Err(error) => format!("Cannot load sessions: {error}"),
        };
        send.send_replace(Snapshot {
            place: place.to_owned(),
            error: Some(error),
            ..Snapshot::default()
        });
        sleep(Duration::from_secs(2)).await;
    }
}

const MAX_READS: usize = 6;
const RECENT: usize = 24;
const TAIL: Seq = 48;

#[derive(Default)]
struct Inbox {
    rows: HashMap<SessionId, Arc<Session>>,
    logs: HashMap<SessionId, Turn>,
    loading: HashSet<SessionId>,
    retry: HashMap<SessionId, Instant>,
}

fn waits(state: SessionState) -> bool {
    matches!(
        state,
        SessionState::WaitingAnswer | SessionState::WaitingApproval
    )
}

impl Inbox {
    fn remove(&mut self, id: &SessionId) {
        self.rows.remove(id);
        self.logs.remove(id);
        self.retry.remove(id);
    }

    fn update(&mut self, info: SessionInfo) {
        if info.archived && info.state == SessionState::Idle {
            self.remove(&info.id);
            return;
        }
        if let Some(old) = self.rows.get(&info.id) {
            if old.info == info {
                return;
            }
            if info.last_seq != old.info.last_seq {
                self.retry.remove(&info.id);
            }
            if info.last_seq < old.info.last_seq {
                self.logs.remove(&info.id);
            }
        }
        let session = Session::from_info(info, &self.logs);
        self.rows.insert(session.info.id.clone(), Arc::new(session));
    }

    fn snapshot(&mut self, now: Timestamp) -> Vec<Arc<Session>> {
        for session in self.rows.values_mut() {
            let quiet = session.info.state == SessionState::Running
                && now.0.saturating_sub(session.last_activity.0) >= 15 * 60 * 1000;
            if quiet && session.warning.is_none() {
                Arc::make_mut(session).warning = Some("No recorded step for 15+ minutes".into());
            }
        }
        let mut rows: Vec<_> = self.rows.values().cloned().collect();
        rows.sort_by(|a, b| (b.info.active_at, &b.info.id).cmp(&(a.info.active_at, &a.info.id)));
        rows
    }

    /// Limit the initial reading of old conversations. All sessions remain in the
    /// list, and a new turn or a request in any of them brings its details back.
    fn work(&mut self, sessions: &[Arc<Session>]) -> Vec<(SessionId, Seq, Turn)> {
        let mut work = Vec::new();
        let mut wanted = HashSet::new();
        let mut recent = 0;
        let mut candidates = Vec::new();
        for row in sessions {
            let info = &row.info;
            if info.state == SessionState::Idle {
                if recent >= RECENT || info.outcome.is_none() {
                    continue;
                }
                recent += 1;
            }
            let id = &info.id;
            wanted.insert(id.clone());
            if self.loading.contains(id)
                || self
                    .retry
                    .get(id)
                    .is_some_and(|next| *next > Instant::now())
                || self
                    .logs
                    .get(id)
                    .is_some_and(|turn| turn.seq == info.last_seq)
            {
                continue;
            }
            candidates.push(info);
        }
        self.logs.retain(|id, _| wanted.contains(id));
        self.retry.retain(|id, _| wanted.contains(id));
        candidates.sort_by_key(|info| (!waits(info.state), info.state == SessionState::Idle));
        for info in candidates {
            if self.loading.len() >= MAX_READS {
                break;
            }
            self.loading.insert(info.id.clone());
            let turn = self.logs.get(&info.id).cloned().unwrap_or_default();
            work.push((info.id.clone(), info.last_seq, turn));
        }
        work
    }

    fn loaded(&mut self, id: &SessionId, result: Result<Turn, String>) {
        self.loading.remove(id);
        let Some(old) = self.rows.get_mut(id) else {
            return;
        };
        match result {
            Ok(turn) if turn.seq <= old.info.last_seq => {
                self.retry.remove(id);
                self.logs.insert(id.clone(), turn);
                *old = Arc::new(Session::from_info(old.info.clone(), &self.logs));
            }
            Ok(_) => {}
            Err(error) => {
                self.retry
                    .insert(id.clone(), Instant::now() + Duration::from_secs(5));
                Arc::make_mut(old).error = Some(error);
            }
        }
    }
}

async fn read(
    agent: Arc<dyn AgentService>,
    id: SessionId,
    seq: Seq,
    mut turn: Turn,
) -> (SessionId, Result<Turn, String>) {
    let read_log = async {
        // On first sight, start near the end, even for a long session. An idle
        // turn needs only an excerpt. A live turn needs every pending request,
        // so widen the tail until its start is included. Later reads resume at
        // the last event we already reduced.
        let mut after = if turn.seq == 0 {
            seq.saturating_sub(TAIL)
        } else {
            turn.seq
        };
        loop {
            turn.seq = after;
            let mut log = agent
                .subscribe(id.clone(), Some(after))
                .await
                .map_err(|error| error.to_string())?;
            while let Some(item) = log.next().await {
                match item {
                    SessionItem::Durable {
                        seq: at,
                        at: when,
                        event,
                    } => {
                        turn.apply(at, when, event);
                        if at >= seq {
                            break;
                        }
                    }
                    SessionItem::Reset => {
                        after = 0;
                        turn = Turn::default();
                    }
                    SessionItem::Snapshot(_) => break,
                    SessionItem::Live(_) => {}
                }
            }
            if turn.seq < seq {
                return Err("Waiting for session events".to_string());
            }
            if after == 0 || turn.started.is_some() || turn.ended {
                return Ok(turn);
            }
            after = after.saturating_sub(seq.saturating_sub(after).max(TAIL));
            turn = Turn::default();
        }
    };
    let result = timeout(Duration::from_secs(30), read_log)
        .await
        .unwrap_or_else(|_| Err("Timed out loading session activity".into()));
    (id, result)
}

impl Session {
    fn from_info(info: SessionInfo, logs: &HashMap<SessionId, Turn>) -> Self {
        let turn = logs.get(&info.id).filter(|turn| turn.seq == info.last_seq);
        let requests = turn
            .filter(|_| waits(info.state))
            .map(|turn| turn.requests.clone())
            .unwrap_or_default();
        let activity = match info.state {
            SessionState::WaitingApproval => "Waiting for approval",
            SessionState::WaitingAnswer => "Waiting for an answer",
            SessionState::Running => turn
                .filter(|t| !t.activity.is_empty())
                .map_or("Working", |t| t.activity.as_str()),
            SessionState::Idle => match info.outcome {
                None => "New session",
                Some(Outcome::Completed) => "Completed",
                Some(Outcome::Cancelled) => "Cancelled",
                Some(Outcome::Failed) => "Failed",
            },
        };
        let last_activity = info.active_at;
        let warning = turn
            .filter(|t| t.failures >= 3 && info.state == SessionState::Running)
            .map(|_| "Three or more tools failed in a row".into());
        Self {
            activity: activity.to_string(),
            progress: turn.and_then(|t| t.progress),
            started: turn.and_then(|t| t.started),
            summary: turn.map(Turn::summary).unwrap_or_default(),
            last_activity,
            warning,
            error: None,
            requests,
            info,
        }
    }
}

/// A projection of the current or most recent turn. No tool output, reasoning or
/// conversation history is kept here.
#[derive(Clone, Default)]
struct Turn {
    seq: Seq,
    ended: bool,
    started: Option<Timestamp>,
    requests: Vec<Request>,
    activity: String,
    progress: Progress,
    calls: HashMap<ToolCallId, String>,
    pending_plan: Option<(ToolCallId, Progress)>,
    results: usize,
    errors: usize,
    failures: usize,
    reply: String,
}

fn excerpt(text: &str) -> String {
    let mut chars = text.trim().chars();
    let text: String = chars.by_ref().take(220).collect();
    let mut line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if chars.next().is_some() {
        line.push('…');
    }
    line
}

impl Turn {
    fn apply(&mut self, seq: Seq, at: Timestamp, event: SessionEvent) {
        if seq <= self.seq {
            return;
        }
        self.seq = seq;
        match event {
            SessionEvent::TurnStarted { .. } => {
                *self = Self {
                    seq,
                    started: Some(at),
                    activity: "Thinking".into(),
                    ..Self::default()
                };
            }
            SessionEvent::AssistantMessage { content, .. } => {
                for block in content {
                    match block {
                        Block::ToolCall {
                            id,
                            name,
                            arguments,
                        } => {
                            self.activity = format!("Running {}", excerpt(&name));
                            if name == "update_plan" {
                                self.pending_plan = Some((id.clone(), progress(&arguments)));
                            }
                            self.calls.insert(id, name);
                        }
                        Block::Text { text, .. } if !text.trim().is_empty() => {
                            self.reply = excerpt(&text);
                        }
                        _ => {}
                    }
                }
            }
            SessionEvent::ToolResult { call, output, .. } => {
                self.results += 1;
                let name = self.calls.remove(&call).unwrap_or_else(|| "tool".into());
                if self
                    .pending_plan
                    .as_ref()
                    .is_some_and(|(id, _)| *id == call)
                    && let Some((_, plan)) = self.pending_plan.take()
                    && !output.is_error
                {
                    self.progress = plan;
                }
                if output.is_error {
                    self.errors += 1;
                    self.failures += 1;
                    self.activity = format!("{} failed", excerpt(&name));
                } else {
                    self.failures = 0;
                    self.activity = format!("Finished {}", excerpt(&name));
                }
            }
            SessionEvent::ApprovalRequested { approval, call, .. } => {
                self.requests.push(Request::Approval {
                    id: approval,
                    call,
                    seq,
                });
            }
            SessionEvent::ApprovalResolved { approval, .. } => {
                self.requests.retain(
                    |request| !matches!(request, Request::Approval { id, .. } if *id == approval),
                );
            }
            SessionEvent::QuestionAsked { question, ask, .. } => {
                self.requests.push(Request::Question {
                    id: question,
                    ask,
                    seq,
                });
            }
            SessionEvent::QuestionAnswered { question, .. } => {
                self.requests.retain(
                    |request| !matches!(request, Request::Question { id, .. } if *id == question),
                );
            }
            SessionEvent::TurnEnded { outcome, .. } => {
                self.ended = true;
                self.requests.clear();
                self.calls.clear();
                self.pending_plan = None;
                if let TurnOutcome::Cancelled { reason } | TurnOutcome::Failed { reason } = outcome
                {
                    self.reply = excerpt(&reason);
                }
            }
            _ => {}
        }
    }

    fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.results > 0 {
            let calls = if self.results == 1 {
                "tool call"
            } else {
                "tool calls"
            };
            let at_least = if self.started.is_some() {
                ""
            } else {
                "At least "
            };
            parts.push(format!("{at_least}{} {calls}", self.results));
        }
        if self.errors > 0 {
            parts.push(format!("{} failed", self.errors));
        }
        if !self.reply.is_empty() {
            parts.push(self.reply.clone());
        }
        parts.join(" · ")
    }
}

/// Only a plan published by the agent gives a denominator for progress.
fn progress(arguments: &str) -> Progress {
    let plan: serde_json::Value = serde_json::from_str(arguments).ok()?;
    let steps = plan["steps"].as_array()?;
    if steps.is_empty() || steps.len() > 50 {
        return None;
    }
    let mut done = 0;
    for step in steps {
        match step["status"].as_str()? {
            "done" => done += 1,
            "pending" | "in_progress" => {}
            _ => return None,
        }
    }
    Some((done, steps.len()))
}

#[cfg(test)]
mod tests {
    use contract_agent::{AgentId, Answer, Mode, ParentTurn, Reply, RequestKey, TurnId};
    use serde_json::json;

    use super::*;

    fn info(id: &str, state: SessionState, last_seq: Seq) -> SessionInfo {
        SessionInfo {
            id: SessionId::new(id),
            agent: AgentId::new("default"),
            title: id.to_string(),
            model: None,
            cwd: "/work".into(),
            project: "/work".into(),
            parent: None,
            state,
            last_seq,
            archived: false,
            updated_at: Timestamp(last_seq),
            active_at: Timestamp(last_seq),
            effort: None,
            mode: Mode::Ask,
            outcome: None,
        }
    }

    fn ask() -> SessionEvent {
        SessionEvent::QuestionAsked {
            question: QuestionId::new("q"),
            turn: TurnId::new("t"),
            ask: Question {
                text: "Which target?".into(),
                options: vec![],
                multiple: false,
            },
        }
    }

    fn approval() -> SessionEvent {
        SessionEvent::ApprovalRequested {
            approval: ApprovalId::new("a"),
            turn: TurnId::new("t"),
            call: ToolCall {
                id: ToolCallId::new("call"),
                name: "shell".into(),
                arguments: json!({"command": "cargo test"}),
            },
            parent: None,
            offers: vec![],
        }
    }

    #[test]
    fn snoozing_one_request_preserves_other_requests_and_expires() {
        use crate::queue::{Memory, Page, Queue};
        let mut turn = Turn::default();
        turn.apply(1, Timestamp(1), ask());
        turn.apply(2, Timestamp(2), approval());
        let info = info("worker", SessionState::WaitingApproval, 2);
        let logs = HashMap::from([(info.id.clone(), turn)]);
        let snapshot = Snapshot {
            ready: true,
            sessions: vec![Arc::new(Session::from_info(info, &logs))],
            ..Snapshot::default()
        };
        let mut memory = Memory::default();
        let before = Queue::build(&snapshot, &memory, 5);
        assert_eq!(before.rows(Page::Needs).len(), 2);
        let key = before.rows(Page::Needs)[0].key.clone();
        memory.later.insert(key.clone(), 20);
        let json = serde_json::to_string(&memory).unwrap();
        assert!(!json.contains("cargo test") && !json.contains("Which target?"));
        let memory = serde_json::from_str(&json).unwrap();
        let during = Queue::build(&snapshot, &memory, 19);
        assert_eq!(during.rows(Page::Later)[0].key, key);
        assert_eq!(during.rows(Page::Needs).len(), 1);
        let after = Queue::build(&snapshot, &memory, 20);
        assert!(after.rows(Page::Later).is_empty());
        assert_eq!(after.rows(Page::Needs).len(), 2);
    }

    #[test]
    fn only_seen_unpinned_successes_age_out_of_mission_control() {
        use crate::queue::{Memory, Page, Queue};
        let mut info = info("old", SessionState::Idle, 10);
        info.outcome = Some(Outcome::Completed);
        let id = info.id.clone();
        let snapshot = Snapshot {
            ready: true,
            sessions: vec![Arc::new(Session::from_info(info, &HashMap::new()))],
            ..Snapshot::default()
        };
        let now = 8 * 86_400_000;
        let mut memory = Memory::default();
        let before = Queue::build(&snapshot, &memory, now);
        assert_eq!(before.rows(Page::CatchUp).len(), 1);
        assert_eq!(before.rows(Page::Missions).len(), 1);
        memory.update(&snapshot);
        let after = Queue::build(&snapshot, &memory, now);
        assert!(after.rows(Page::CatchUp).is_empty());
        assert!(after.rows(Page::Missions).is_empty());
        assert_eq!(after.older, 1);
        memory.pinned.insert(id);
        assert_eq!(
            Queue::build(&snapshot, &memory, now)
                .rows(Page::Missions)
                .len(),
            1
        );
    }

    #[test]
    fn the_id_of_a_decision_belongs_to_the_child_that_asked() {
        let mut inbox = Inbox::default();
        let parent = info("parent", SessionState::Running, 10);
        let mut child = info("child", SessionState::WaitingApproval, 2);
        child.parent = Some(ParentTurn {
            session: parent.id.clone(),
            turn: TurnId::new("parent turn"),
        });
        let id = child.id.clone();
        inbox.update(parent);
        inbox.update(child.clone());
        let rows = inbox.snapshot(Timestamp(10));
        let work = inbox.work(&rows);
        assert_eq!(work[0].0, id);
        let mut turn = Turn::default();
        turn.apply(1, Timestamp(1), ask());
        turn.apply(2, Timestamp(2), approval());
        turn.apply(2, Timestamp(2), approval());
        inbox.loaded(&id, Ok(turn.clone()));
        let questions = &inbox.rows[&id].requests;
        assert_eq!(questions.len(), 2);
        assert_eq!(questions[0].seq(), 1);
        assert_ne!(questions[0].key(), questions[1].key());
        assert!(inbox.rows[&SessionId::new("parent")].requests.is_empty());

        // Another window approved one request. Until the cursor catches up we must
        // never show the old approval even though a question is still pending.
        child.state = SessionState::WaitingAnswer;
        child.last_seq = 3;
        inbox.update(child.clone());
        assert!(inbox.rows[&id].requests.is_empty());
        turn.apply(
            3,
            Timestamp(3),
            SessionEvent::ApprovalResolved {
                approval: ApprovalId::new("a"),
                answer: Answer::approve(),
            },
        );
        inbox.loaded(&id, Ok(turn.clone()));
        assert!(matches!(
            inbox.rows[&id].requests.as_slice(),
            [Request::Question { .. }]
        ));
        turn.apply(
            4,
            Timestamp(4),
            SessionEvent::QuestionAnswered {
                question: QuestionId::new("q"),
                reply: Reply::Text("Linux".into()),
            },
        );
        assert!(turn.requests.is_empty());
        child.archived = true;
        child.state = SessionState::Idle;
        inbox.update(child);
        inbox.loaded(&id, Ok(turn));
        assert!(!inbox.rows.contains_key(&id));
        assert!(!inbox.logs.contains_key(&id));
    }

    #[test]
    fn a_new_turn_resets_requests_and_warnings() {
        let mut turn = Turn::default();
        turn.apply(1, Timestamp(1), approval());
        turn.failures = 3;
        let mut inbox = Inbox::default();
        let mut running = info("busy", SessionState::Running, 1);
        inbox.update(running.clone());
        inbox.loaded(&running.id, Ok(turn.clone()));
        assert!(inbox.rows[&running.id].warning.is_some());
        turn.apply(
            2,
            Timestamp(12),
            SessionEvent::TurnStarted {
                turn: TurnId::new("next"),
                key: RequestKey("key".into()),
            },
        );
        running.last_seq = 2;
        running.active_at = Timestamp(12);
        inbox.update(running.clone());
        inbox.loaded(&running.id, Ok(turn));
        let row = &inbox.snapshot(Timestamp(10))[0];
        assert!(row.warning.is_none() && row.requests.is_empty());
        assert_eq!(row.started, Some(Timestamp(12)));
        assert_eq!(row.last_activity, Timestamp(12));
        assert!(inbox.snapshot(Timestamp(900_012))[0].warning.is_some());
        running.last_seq = 3;
        running.active_at = Timestamp(900_013);
        inbox.update(running);
        assert!(inbox.snapshot(Timestamp(900_014))[0].warning.is_none());
    }

    #[test]
    fn many_recent_turns_leave_room_for_a_request() {
        let mut inbox = Inbox::default();
        for at in 2..=150 {
            let mut done = info(&format!("turn-{at}"), SessionState::Idle, at);
            done.outcome = Some(Outcome::Completed);
            inbox.update(done);
        }
        let pending = info("old", SessionState::WaitingAnswer, 1);
        inbox.update(pending.clone());
        let rows = inbox.snapshot(Timestamp(160));
        let first = inbox.work(&rows);
        assert_eq!(first.len(), MAX_READS);
        assert_eq!(first[0].0, pending.id);
        assert!(inbox.work(&rows).is_empty());

        for (id, seq, _) in first {
            inbox.loaded(
                &id,
                Ok(Turn {
                    seq,
                    ..Turn::default()
                }),
            );
        }
        while !inbox.work(&rows).is_empty() {
            for id in inbox.loading.clone() {
                let seq = inbox.rows[&id].info.last_seq;
                inbox.loaded(
                    &id,
                    Ok(Turn {
                        seq,
                        ..Turn::default()
                    }),
                );
            }
        }
        assert_eq!(inbox.logs.len(), RECENT + 1);
        assert!(inbox.logs.contains_key(&pending.id));
    }

    #[test]
    fn progress_only_uses_known_steps() {
        assert_eq!(progress("bad arguments"), None);
        assert_eq!(progress(r#"{"steps":[]}"#), None);
        assert_eq!(progress(r#"{"steps":[{"status":"skipped"}]}"#), None);
        let plan = r#"{"steps":[{"status":"done"},{"status":"in_progress"},{"status":"pending"}]}"#;
        assert_eq!(progress(plan), Some((1, 3)));
    }
}
