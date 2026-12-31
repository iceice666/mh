//! The two subscriptions.

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

use contract_agent::{
    EventStream, LiveEvent, ReplySnapshot, Seq, SessionEvent, SessionId, SessionItem,
    SessionListItem, SessionListStream, ToolCallId, TurnId,
};
use contract_llm::Block;
use contract_session::{Committed, SessionStore};
use futures_util::{StreamExt as _, stream};
use mh_core::CancellationToken;
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::{RecvError, TryRecvError};

use crate::service::Service;
use crate::session::{Session, decode};

/// How many events one read of the log returns.
const PAGE: u32 = 200;

struct Events {
    store: Arc<dyn SessionStore>,
    session: Arc<Session>,
    gone: CancellationToken,
    commits: broadcast::Receiver<Committed>,
    live: broadcast::Receiver<LiveEvent>,
    ready: VecDeque<SessionItem>,
    /// The last event that was read.
    seq: Seq,
    /// The log can have more.
    behind: bool,
    /// Goes out when the log is read up to now.
    snapshot: Option<Option<ReplySnapshot>>,
    /// Waits until the events before it are out.
    held: Option<LiveEvent>,
    done: Done,
    /// The session was deleted, and the subscriber knows it.
    has_ended: bool,
}

/// How far the log has been read. What is live about anything before that is old.
#[derive(Default)]
struct Done {
    /// The newest turn. `None` when no event of a turn was read yet.
    turn: Option<TurnId>,
    /// The number of its replies in the log.
    replies: u32,
    has_ended: bool,
    /// The calls of the turn that have a result.
    calls: HashSet<ToolCallId>,
}

impl Done {
    fn take(&mut self, event: &SessionEvent) {
        let turn = match event {
            SessionEvent::TurnStarted { turn, .. }
            | SessionEvent::AssistantMessage { turn, .. }
            | SessionEvent::ToolResult { turn, .. }
            | SessionEvent::TurnEnded { turn, .. } => turn,
            _ => return,
        };
        if self.turn.as_ref() != Some(turn) {
            *self = Self {
                turn: Some(turn.clone()),
                ..Self::default()
            };
        }
        match event {
            SessionEvent::AssistantMessage { reply, content, .. } => {
                self.replies = reply + 1;
                // A model can use the id of an earlier call again.
                for block in content {
                    if let Block::ToolCall { id, .. } = block {
                        self.calls.remove(id);
                    }
                }
            }
            SessionEvent::ToolResult { call, .. } => drop(self.calls.insert(call.clone())),
            SessionEvent::TurnEnded { .. } => self.has_ended = true,
            _ => {}
        }
    }

    /// The start of a turn is always read before anything live about it. So another turn
    /// than the newest one is an old one.
    fn has_turn(&self, turn: &TurnId) -> bool {
        self.turn
            .as_ref()
            .is_some_and(|newest| newest != turn || self.has_ended)
    }

    fn has_reply(&self, turn: &TurnId, reply: u32) -> bool {
        self.has_turn(turn) || reply < self.replies
    }

    fn has(&self, live: &LiveEvent) -> bool {
        match live {
            LiveEvent::AssistantDelta { turn, reply, .. }
            | LiveEvent::WebSearch { turn, reply, .. }
            | LiveEvent::ReasoningDelta { turn, reply, .. }
            | LiveEvent::Retrying { turn, reply, .. } => self.has_reply(turn, *reply),
            LiveEvent::ToolProgress { turn, call, .. } => {
                self.has_turn(turn) || self.calls.contains(call)
            }
        }
    }
}

/// The events of a session after `after`, then the new ones.
pub fn events(service: &Service, session: Arc<Session>, after: Seq) -> EventStream {
    // First the notices, then the log. The other way round misses events.
    let commits = service.store.watch();
    let (live, snapshot) = join_live(&session);
    let events = Events {
        store: service.store.clone(),
        session,
        gone: service.gone.clone(),
        commits,
        live,
        ready: VecDeque::new(),
        seq: after,
        behind: true,
        snapshot: Some(snapshot),
        held: None,
        done: Done::default(),
        has_ended: false,
    };
    stream::unfold(events, |mut events| async move {
        let item = events.next().await?;
        Some((item, events))
    })
    .boxed()
}

/// With the lock, so that the first delta follows the snapshot without a gap.
fn join_live(session: &Session) -> (broadcast::Receiver<LiveEvent>, Option<ReplySnapshot>) {
    let data = session.data();
    (session.live.subscribe(), data.reply.clone())
}

impl Events {
    async fn next(&mut self) -> Option<SessionItem> {
        loop {
            if self.has_ended {
                return None;
            }
            // Nothing of a deleted session is of use, also what was read already.
            if self.session.deleted.is_cancelled() {
                self.has_ended = true;
                return Some(SessionItem::Reset);
            }
            if let Some(item) = self.ready.pop_front() {
                return Some(item);
            }
            if self.behind {
                self.read().await?;
                continue;
            }
            if let Some(snapshot) = self.snapshot.take() {
                let is_new = |s: &ReplySnapshot| !self.done.has_reply(&s.turn, s.reply);
                return Some(SessionItem::Snapshot(snapshot.filter(is_new)));
            }
            if let Some(live) = self.held.take() {
                if self.done.has(&live) {
                    continue;
                }
                return Some(SessionItem::Live(live));
            }
            tokio::select! {
                biased;
                commit = self.commits.recv() => match commit {
                    Ok(commit) => self.notice(&commit),
                    Err(RecvError::Lagged(_)) => self.behind = true,
                    Err(RecvError::Closed) => return None,
                },
                live = self.live.recv() => match live {
                    Ok(live) => {
                        self.held = Some(live);
                        // A commit from before this event is already in the channel.
                        self.notices();
                    }
                    Err(RecvError::Lagged(_)) => {
                        let (live, snapshot) = join_live(&self.session);
                        self.live = live;
                        self.snapshot = Some(snapshot);
                        self.notices();
                    }
                    Err(RecvError::Closed) => return None,
                },
                () = self.gone.cancelled() => return None,
                // The top of the loop says so.
                () = self.session.deleted.cancelled() => {}
            }
        }
    }

    fn notice(&mut self, commit: &Committed) {
        self.behind |= commit.session == self.session.id && commit.last_seq > self.seq;
    }

    /// Takes the notices that are there.
    fn notices(&mut self) {
        loop {
            match self.commits.try_recv() {
                Ok(commit) => self.notice(&commit),
                Err(TryRecvError::Lagged(_)) => self.behind = true,
                Err(TryRecvError::Empty | TryRecvError::Closed) => return,
            }
        }
    }

    /// Reads the next events. `None` ends the subscription.
    async fn read(&mut self) -> Option<()> {
        let page = self.store.read(&self.session.id, self.seq, PAGE).await;
        let page = match page {
            Ok(page) => page,
            Err(error) => {
                tracing::error!(session = %self.session.id, %error, "a subscription ends");
                return None;
            }
        };
        self.behind = page.len() == PAGE as usize;
        for stored in page {
            let (seq, at) = (stored.seq, stored.at);
            self.seq = seq;
            if let Some(event) = decode(stored) {
                self.done.take(&event);
                self.ready
                    .push_back(SessionItem::Durable { seq, at, event });
            }
        }
        Some(())
    }
}

struct List {
    service: Arc<Service>,
    changes: broadcast::Receiver<SessionId>,
    ready: VecDeque<SessionListItem>,
    /// The sessions that the subscriber has.
    known: HashSet<SessionId>,
}

/// All sessions, then every change.
pub fn sessions(service: Arc<Service>) -> SessionListStream {
    let list = List {
        changes: service.changes.subscribe(),
        ready: snapshot(&service, &HashSet::new()),
        service,
        known: HashSet::new(),
    };
    stream::unfold(list, |mut list| async move {
        let item = list.next().await?;
        Some((item, list))
    })
    .boxed()
}

/// A snapshot has no mark at its start, so the subscriber cannot know which of its
/// sessions a later one does not have. `known` are those sessions: the ones that are
/// gone come first.
fn snapshot(service: &Service, known: &HashSet<SessionId>) -> VecDeque<SessionListItem> {
    let all: Vec<_> = service.sessions().iter().map(|s| service.info(s)).collect();
    let is_gone = |id: &&SessionId| !all.iter().any(|session| session.id == **id);
    let gone = known.iter().filter(is_gone).cloned();
    let gone: Vec<_> = gone.map(SessionListItem::Removed).collect();
    let sessions = all.into_iter().map(SessionListItem::Session);
    let items = gone.into_iter().chain(sessions);
    items.chain([SessionListItem::SnapshotEnd]).collect()
}

impl List {
    async fn next(&mut self) -> Option<SessionListItem> {
        loop {
            if let Some(item) = self.ready.pop_front() {
                match &item {
                    SessionListItem::Session(session) => {
                        self.known.insert(session.id.clone());
                    }
                    SessionListItem::Removed(session) => drop(self.known.remove(session)),
                    SessionListItem::SnapshotEnd => {}
                }
                return Some(item);
            }
            let first = tokio::select! {
                biased;
                change = self.changes.recv() => change,
                () = self.service.gone.cancelled() => return None,
            };
            // Several changes of a session become one item.
            let mut changed = HashSet::new();
            let mut change = first.map_err(|error| match error {
                RecvError::Lagged(n) => TryRecvError::Lagged(n),
                RecvError::Closed => TryRecvError::Closed,
            });
            loop {
                match change {
                    Ok(id) => drop(changed.insert(id)),
                    Err(TryRecvError::Lagged(_)) => {
                        self.changes = self.changes.resubscribe();
                        self.ready = snapshot(&self.service, &self.known);
                        break;
                    }
                    Err(TryRecvError::Closed) => return None,
                    Err(TryRecvError::Empty) => break,
                }
                change = self.changes.try_recv();
            }
            if self.ready.is_empty() {
                let items = changed
                    .into_iter()
                    .map(|id| match self.service.session(&id) {
                        Ok(session) => SessionListItem::Session(self.service.info(&session)),
                        // Only a deleted session is not there any more.
                        Err(_) => SessionListItem::Removed(id),
                    });
                self.ready = items.collect();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use contract_tools::ToolOutput;

    use super::*;

    #[test]
    fn the_progress_of_a_finished_call_is_old() {
        let turn = TurnId::new("t");
        let call = ToolCallId::new("c");
        let progress = LiveEvent::ToolProgress {
            turn: turn.clone(),
            call: call.clone(),
            text: String::new(),
        };
        let reply = |reply| SessionEvent::AssistantMessage {
            turn: turn.clone(),
            reply,
            origin: None,
            content: vec![Block::ToolCall {
                id: call.clone(),
                name: String::new(),
                arguments: String::new(),
            }],
            usage: Default::default(),
            incomplete: false,
        };
        let mut done = Done::default();
        done.take(&reply(0));
        assert!(!done.has(&progress));
        done.take(&SessionEvent::ToolResult {
            turn: turn.clone(),
            call: call.clone(),
            output: ToolOutput::ok(""),
        });
        assert!(done.has(&progress));
        // The model uses the same id again.
        done.take(&reply(1));
        assert!(!done.has(&progress));
    }
}
