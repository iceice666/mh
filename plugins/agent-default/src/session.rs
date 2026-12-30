//! What the plugin keeps in memory about a session. All of it comes from the log, apart
//! from the turn in progress.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use contract_agent::{
    AgentId, Answer, ApprovalId, LiveEvent, ModelId, ParentTurn, ReplySnapshot, RequestKey, Seq,
    SessionEvent, SessionId, SessionOpts, SessionState, Timestamp, TurnId, TurnOutcome,
};
use contract_session::StoredEvent;
use mh_core::CancellationToken;
use tokio::sync::{broadcast, oneshot, watch};

/// How many live events a slow subscriber can be behind before it gets a new snapshot.
const LIVE_CAPACITY: usize = 1024;

/// How much of the first user message becomes the title, in characters.
const TITLE_LENGTH: usize = 60;

pub struct Session {
    pub id: SessionId,
    pub agent: AgentId,
    pub parent: Option<ParentTurn>,
    pub cwd: PathBuf,
    cwd_is_default: bool,
    /// The model in `SessionCreated`. `Data::model` is the one of now.
    first_model: Option<ModelId>,
    /// Held during every write to the log, together with the check that allows it and
    /// the change of `data` that follows from it.
    pub log: tokio::sync::Mutex<()>,
    data: Mutex<Data>,
    /// Sent only while `data` is locked, so that it fits the snapshot in there.
    pub live: broadcast::Sender<LiveEvent>,
    /// Whether a turn is running.
    pub busy: watch::Sender<bool>,
}

pub struct Data {
    pub last_seq: Seq,
    pub updated_at: Timestamp,
    pub title: Option<String>,
    pub model: Option<ModelId>,
    /// The keys of the prompts, with the `seq` of the `UserMessage`.
    pub prompts: HashMap<RequestKey, (TurnId, Seq)>,
    pub approvals: HashMap<ApprovalId, ApprovalState>,
    pub last_outcome: Option<TurnOutcome>,
    /// The turn in the log that has no `TurnEnded` yet, with the `seq` of `TurnStarted`.
    pub open_turn: Option<(TurnId, Seq)>,
    pub running: Option<Running>,
    /// The reply in progress.
    pub reply: Option<ReplySnapshot>,
}

pub enum ApprovalState {
    Waiting(oneshot::Sender<Answer>),
    Resolved(Answer),
}

pub struct Running {
    pub turn: TurnId,
    pub cancel: CancellationToken,
    /// Why it was cancelled, if somebody said so.
    pub reason: Option<String>,
}

/// `~` is the home directory of the agent. A client on another machine cannot know it.
pub fn from_home(cwd: &Path) -> PathBuf {
    match cwd.strip_prefix("~").ok().zip(std::env::home_dir()) {
        Some((rest, home)) => home.join(rest),
        None => cwd.to_path_buf(),
    }
}

impl Session {
    /// The session of a `SessionCreated` event, and its request key. `None` for any
    /// other event.
    pub fn new(id: SessionId, at: Timestamp, created: SessionEvent) -> Option<(RequestKey, Self)> {
        let SessionEvent::SessionCreated {
            key,
            agent,
            model,
            parent,
            cwd,
            cwd_is_default,
        } = created
        else {
            return None;
        };
        let session = Self {
            id,
            agent,
            parent,
            cwd,
            cwd_is_default,
            first_model: model.clone(),
            log: tokio::sync::Mutex::new(()),
            data: Mutex::new(Data {
                last_seq: 0,
                updated_at: at,
                title: None,
                model,
                prompts: HashMap::new(),
                approvals: HashMap::new(),
                last_outcome: None,
                open_turn: None,
                running: None,
                reply: None,
            }),
            live: broadcast::Sender::new(LIVE_CAPACITY),
            busy: watch::Sender::new(false),
        };
        Some((key, session))
    }

    /// Never held across an `.await`.
    pub fn data(&self) -> MutexGuard<'_, Data> {
        self.data.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the session was made with these options.
    pub fn was_made_with(&self, opts: &SessionOpts) -> bool {
        let same_cwd = match &opts.cwd {
            None => self.cwd_is_default,
            Some(_) if self.cwd_is_default => false,
            // The directory can be gone in the meantime.
            Some(cwd) => {
                let cwd = from_home(cwd);
                std::fs::canonicalize(&cwd).unwrap_or(cwd) == self.cwd
            }
        };
        same_cwd
            && self.agent == opts.agent
            && self.first_model == opts.model
            && self.parent == opts.parent
    }

    /// Whether this turn runs and has not been told to stop.
    pub fn token_of(&self, turn: &TurnId) -> Option<CancellationToken> {
        let data = self.data();
        let running = data.running.as_ref().filter(|r| r.turn == *turn)?;
        (!running.cancel.is_cancelled()).then(|| running.cancel.clone())
    }
}

impl Data {
    /// Takes over what an event in the log changes.
    pub fn apply(&mut self, seq: Seq, at: Timestamp, event: &SessionEvent) {
        self.last_seq = self.last_seq.max(seq);
        self.updated_at = self.updated_at.max(at);
        match event {
            SessionEvent::UserMessage { input } if self.title.is_none() => {
                let start: String = input.text.trim_start().chars().take(TITLE_LENGTH).collect();
                self.title = Some(
                    start
                        .replace(char::is_whitespace, " ")
                        .trim_end()
                        .to_string(),
                );
            }
            SessionEvent::TurnStarted { turn, key } => {
                // The `UserMessage` is in the same batch, right before this event.
                self.prompts.insert(key.clone(), (turn.clone(), seq - 1));
                self.open_turn = Some((turn.clone(), seq));
            }
            SessionEvent::ModelChanged { model } => self.model = model.clone(),
            SessionEvent::ApprovalResolved { approval, answer } => {
                let resolved = ApprovalState::Resolved(answer.clone());
                let before = self.approvals.insert(approval.clone(), resolved);
                if let Some(ApprovalState::Waiting(waiting)) = before {
                    // Nobody waits when the handler that asked is gone.
                    let _ = waiting.send(answer.clone());
                }
            }
            // It is in the log now, so it is not in progress any more.
            SessionEvent::AssistantMessage { .. } => self.reply = None,
            SessionEvent::TurnEnded { outcome, .. } => {
                self.reply = None;
                self.last_outcome = Some(outcome.clone());
                self.open_turn = None;
            }
            _ => {}
        }
    }

    pub fn state(&self) -> SessionState {
        let is_waiting = |state: &ApprovalState| matches!(state, ApprovalState::Waiting(_));
        if self.approvals.values().any(is_waiting) {
            SessionState::WaitingApproval
        } else if self.running.is_some() {
            SessionState::Running
        } else {
            SessionState::Idle
        }
    }
}

/// The event in the log. `None` for one that this version cannot read.
pub fn decode(stored: StoredEvent) -> Option<SessionEvent> {
    let (session, seq) = (stored.session, stored.seq);
    match SessionEvent::from_stored(&stored.kind, stored.json) {
        Ok(event) => event,
        Err(error) => {
            tracing::error!(%session, seq, %error, "an event in the log is left out");
            None
        }
    }
}
