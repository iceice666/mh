//! What the plugin keeps in memory about a session. All of it comes from the log, apart
//! from the turn in progress.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use contract_agent::{
    AgentDef, AgentId, Answer, ApprovalId, Effort, ForkPoint, LiveEvent, Mode, ModelId, ParentTurn,
    Question, QuestionId, QueueKind, QueuedId, RenamedBy, Reply, ReplySnapshot, RequestKey, Rule,
    Seq, SessionEvent, SessionId, SessionOpts, SessionState, Timestamp, TurnId, TurnOutcome,
    UserInput,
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
    /// The definition of the role that the user wrote in a file. A definition that a
    /// plugin registered with the same id wins over it.
    pub role: OnceLock<Arc<AgentDef>>,
    pub parent: Option<ParentTurn>,
    /// The session and the event that this one is a copy of, up to there.
    pub forked_from: Option<ForkPoint>,
    pub cwd: PathBuf,
    /// The directory that the session counts to. It is `cwd` when nothing else was
    /// said.
    pub project: PathBuf,
    /// What `SessionCreated` has.
    first_project: Option<PathBuf>,
    cwd_is_default: bool,
    /// What `SessionCreated` has. `Data` has the values of now.
    first_model: Option<ModelId>,
    first_effort: Option<Effort>,
    first_mode: Mode,
    /// Held during every write to the log, together with the check that allows it and
    /// the change of `data` that follows from it.
    pub log: tokio::sync::Mutex<()>,
    data: Mutex<Data>,
    /// Sent only while `data` is locked, so that it fits the snapshot in there.
    pub live: broadcast::Sender<LiveEvent>,
    /// Whether a turn is running.
    pub busy: watch::Sender<bool>,
    /// Cancelled, with `log` held, when the session is deleted. Nothing is written to
    /// its log after that.
    pub deleted: CancellationToken,
}

pub struct Data {
    pub last_seq: Seq,
    pub updated_at: Timestamp,
    /// The time of the last event of a turn.
    pub active_at: Timestamp,
    /// The start of the first user message.
    pub title: Option<String>,
    /// The name that the user or a model gave.
    pub name: Option<(String, RenamedBy)>,
    pub archived: bool,
    pub model: Option<ModelId>,
    pub effort: Option<Effort>,
    pub mode: Mode,
    /// What the user allowed with an answer in this session.
    pub rules: Vec<Rule>,
    /// The keys of the prompts that are a part of a turn, with the `seq` of the
    /// `UserMessage`.
    pub prompts: HashMap<RequestKey, (TurnId, Seq)>,
    /// The inputs that wait, the oldest first.
    pub queue: Vec<Waiting>,
    /// The keys of the inputs that went back to the user.
    pub returned: HashMap<RequestKey, QueuedId>,
    /// The keys of inputs that went into a turn before this process started. Which turn
    /// that was is in the log, after the `seq` here.
    pub steered: HashMap<RequestKey, (QueuedId, Seq)>,
    pub approvals: HashMap<ApprovalId, ApprovalState>,
    pub questions: HashMap<QuestionId, QuestionState>,
    pub last_outcome: Option<TurnOutcome>,
    /// The turn in the log that has no `TurnEnded` yet, with the `seq` of `TurnStarted`.
    pub open_turn: Option<(TurnId, Seq)>,
    pub running: Option<Running>,
    /// The reply in progress.
    pub reply: Option<ReplySnapshot>,
    /// How much readable reasoning the attempt in progress has sent, in bytes.
    pub reasoned: u64,
    /// The input tokens of the last model call, to see when the context gets full.
    /// Not from the log: after a start, the first call says it again.
    pub context: u64,
}

/// An input in the queue.
#[derive(Clone)]
pub struct Waiting {
    pub id: QueuedId,
    pub key: RequestKey,
    pub input: UserInput,
    pub how: QueueKind,
    /// Of its `InputQueued`.
    pub seq: Seq,
}

pub enum QuestionState {
    Waiting {
        reply: oneshot::Sender<Reply>,
        /// What a reply has to fit to.
        ask: Question,
    },
    Answered(Reply),
}

pub enum ApprovalState {
    Waiting {
        answer: oneshot::Sender<Answer>,
        /// The rules that the answer can keep.
        offers: Vec<Rule>,
    },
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
            effort,
            mode,
            project,
            forked_from,
        } = created
        else {
            return None;
        };
        let session = Self {
            id,
            agent,
            role: OnceLock::new(),
            parent,
            forked_from,
            project: project.clone().unwrap_or_else(|| cwd.clone()),
            first_project: project,
            cwd,
            cwd_is_default,
            first_model: model.clone(),
            first_effort: effort.clone(),
            first_mode: mode,
            log: tokio::sync::Mutex::new(()),
            data: Mutex::new(Data {
                last_seq: 0,
                updated_at: at,
                active_at: at,
                title: None,
                name: None,
                archived: false,
                model,
                effort,
                mode,
                rules: Vec::new(),
                prompts: HashMap::new(),
                queue: Vec::new(),
                returned: HashMap::new(),
                steered: HashMap::new(),
                approvals: HashMap::new(),
                questions: HashMap::new(),
                last_outcome: None,
                open_turn: None,
                running: None,
                reply: None,
                reasoned: 0,
                context: 0,
            }),
            live: broadcast::Sender::new(LIVE_CAPACITY),
            busy: watch::Sender::new(false),
            deleted: CancellationToken::new(),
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
        let same_project = match &opts.project {
            None => self.first_project.is_none(),
            Some(project) => {
                let project = from_home(project);
                let real = std::fs::canonicalize(&project).unwrap_or(project);
                Some(&real) == self.first_project.as_ref()
            }
        };
        same_cwd
            && same_project
            && self.agent == opts.agent
            && self.first_model == opts.model
            && self.first_effort == opts.effort
            && self.first_mode == opts.mode
            && self.parent == opts.parent
    }

    /// Whether this turn runs and has not been told to stop.
    pub fn token_of(&self, turn: &TurnId) -> Option<CancellationToken> {
        let data = self.data();
        let running = data.running.as_ref().filter(|r| r.turn == *turn)?;
        (!running.cancel.is_cancelled()).then(|| running.cancel.clone())
    }
}

/// The start of a text, on one line.
fn title_of(text: &str) -> String {
    let start: String = text.trim_start().chars().take(TITLE_LENGTH).collect();
    start
        .replace(char::is_whitespace, " ")
        .trim_end()
        .to_string()
}

impl Data {
    /// Takes over what an event in the log changes.
    pub fn apply(&mut self, seq: Seq, at: Timestamp, event: &SessionEvent) {
        self.last_seq = self.last_seq.max(seq);
        self.updated_at = self.updated_at.max(at);
        // A new name or mode is not a reason to move the session up in a list.
        let is_setting = matches!(
            event,
            SessionEvent::SessionCreated { .. }
                | SessionEvent::ModelChanged { .. }
                | SessionEvent::ModeChanged { .. }
                | SessionEvent::SessionRenamed { .. }
                | SessionEvent::SessionArchived { .. }
        );
        if !is_setting {
            self.active_at = self.active_at.max(at);
        }
        match event {
            SessionEvent::UserMessage { input, queued } => {
                if self.title.is_none() {
                    self.title = Some(title_of(&input.text));
                }
                let taken = queued.as_ref().and_then(|id| self.unqueue(id));
                // An input that went into the running turn. One that starts a turn has
                // its key in the `TurnStarted` that follows.
                if let (Some(taken), Some((turn, _))) = (taken, &self.open_turn) {
                    self.prompts.insert(taken.key, (turn.clone(), seq));
                }
            }
            SessionEvent::TurnStarted { turn, key } => {
                // The `UserMessage` is in the same batch, right before this event.
                self.prompts.insert(key.clone(), (turn.clone(), seq - 1));
                self.open_turn = Some((turn.clone(), seq));
            }
            SessionEvent::ModelChanged { model, effort } => {
                self.model = model.clone();
                self.effort = effort.clone();
            }
            SessionEvent::ModeChanged { mode } => self.mode = *mode,
            SessionEvent::SessionRenamed { title, by } => {
                self.name = title.clone().map(|title| (title, *by));
            }
            SessionEvent::SessionArchived { archived } => self.archived = *archived,
            SessionEvent::InputQueued {
                queued,
                input,
                key,
                how,
            } => self.queue.push(Waiting {
                id: queued.clone(),
                key: key.clone(),
                input: input.clone(),
                how: *how,
                seq,
            }),
            SessionEvent::InputUnqueued { queued, .. } => {
                if let Some(waiting) = self.unqueue(queued) {
                    self.returned.insert(waiting.key, waiting.id);
                }
            }
            SessionEvent::ApprovalResolved { approval, answer } => {
                if let Answer::Approve {
                    remember: Some(remember),
                } = answer
                    && !self.rules.contains(&remember.rule)
                {
                    // Also one for the directory: its file can be gone.
                    self.rules.push(remember.rule.clone());
                }
                let resolved = ApprovalState::Resolved(answer.clone());
                let before = self.approvals.insert(approval.clone(), resolved);
                if let Some(ApprovalState::Waiting {
                    answer: waiting, ..
                }) = before
                {
                    // Nobody waits when the handler that asked is gone.
                    let _ = waiting.send(answer.clone());
                }
            }
            SessionEvent::QuestionAnswered { question, reply } => {
                let answered = QuestionState::Answered(reply.clone());
                let before = self.questions.insert(question.clone(), answered);
                if let Some(QuestionState::Waiting { reply: waiting, .. }) = before {
                    // Nobody waits when the tool that asked is gone.
                    let _ = waiting.send(reply.clone());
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

    fn unqueue(&mut self, id: &QueuedId) -> Option<Waiting> {
        let at = self.queue.iter().position(|waiting| waiting.id == *id)?;
        Some(self.queue.remove(at))
    }

    /// After the start, when only some kinds of events were applied: sorts out the
    /// inputs that only look as if they still wait. Returns the place in the log from
    /// which the rest has to be read, if the log has to say more.
    pub fn settle_queue(&mut self) -> Option<Seq> {
        // One that started a turn has its key in a `TurnStarted`.
        let prompts = &self.prompts;
        self.queue
            .retain(|waiting| !prompts.contains_key(&waiting.key));
        if self.open_turn.is_some() {
            // The process died in a turn. Only the log knows which ones went into it.
            return self.queue.iter().map(|waiting| waiting.seq).min();
        }
        // No turn ends with an input that waits, so they all went into a turn.
        for waiting in self.queue.drain(..) {
            self.steered.insert(waiting.key, (waiting.id, waiting.seq));
        }
        None
    }

    /// An input that the log shows as a part of a turn, see [`Data::settle_queue`].
    pub fn settle(&mut self, id: &QueuedId) {
        if let Some(waiting) = self.unqueue(id) {
            self.steered.insert(waiting.key, (waiting.id, waiting.seq));
        }
    }

    /// What a list shows: the name, or else the start of the first message.
    pub fn shown_title(&self) -> String {
        let name = self.name.as_ref().map(|(name, _)| name.clone());
        name.or_else(|| self.title.clone()).unwrap_or_default()
    }

    pub fn state(&self) -> SessionState {
        let is_waiting = |state: &ApprovalState| matches!(state, ApprovalState::Waiting { .. });
        let asks = |state: &QuestionState| matches!(state, QuestionState::Waiting { .. });
        if self.approvals.values().any(is_waiting) {
            SessionState::WaitingApproval
        } else if self.questions.values().any(asks) {
            SessionState::WaitingAnswer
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
