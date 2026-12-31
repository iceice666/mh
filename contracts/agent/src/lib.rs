//! Sessions, turns, approvals, agent definitions and the session events.
//!
//! The log of a session is the only truth. The agent loop, the UI and remote clients
//! all derive their state from it. The specification is `plans/agent.md`.

mod event;

use std::path::PathBuf;

use async_trait::async_trait;
pub use contract_auth::{AuthKind, ProviderId};
pub use contract_llm::{
    Effort, KeySource, Message, ModelId, ModelInfo, ProviderInfo, Secret, Usage,
};
pub use contract_session::{
    AgentId, ApprovalId, QueuedId, RequestKey, Seq, SessionId, Timestamp, ToolCallId, TurnId,
};
pub use contract_tools::{Mode, Rule, ToolCall, ToolFilter};
use futures_util::stream::BoxStream;
use mh_core::{Context, Event, Interception, Notification};
use serde::{Deserialize, Serialize};

pub use crate::event::{
    InvalidEvent, LiveEvent, QueueKind, RenamedBy, SessionEvent, SubsessionOutcome, TurnOutcome,
    UnqueueReason,
};

/// The names of the Services in the config, in JS and in RPC.
pub const AGENT_SERVICE: &str = "agent.service";
pub const AGENT_REGISTRY: &str = "agent.registry";
pub const AGENT_APPROVALS: &str = "agent.approvals";

/// The largest input of a `prompt`, in bytes.
pub const MAX_INPUT_BYTES: usize = 4 * 1024 * 1024;

/// The most sessions on one page of `list_sessions`.
pub const MAX_PAGE: u32 = 200;

/// The most names in a [`Listing`].
pub const MAX_NAMES: usize = 2000;

/// The most inputs that can wait for the turn of one session.
pub const MAX_QUEUE: usize = 32;

/// The longest title that `rename_session` takes, in characters.
pub const MAX_TITLE: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionOpts {
    pub agent: AgentId,
    /// `None` uses the model of the agent definition.
    #[serde(default)]
    pub model: Option<ModelId>,
    /// The turn that opens this session. `None` means that the user does.
    #[serde(default)]
    pub parent: Option<ParentTurn>,
    /// On the machine of the agent: an absolute path, or one that begins with `~/`.
    /// `None` uses the default directory of the server.
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    /// The reasoning effort. `None` leaves it to the provider.
    #[serde(default)]
    pub effort: Option<Effort>,
    #[serde(default)]
    pub mode: Mode,
    /// The directory that lists and rules count the session to. `None` is `cwd`. A
    /// session in a worktree names the repository that the worktree came from.
    #[serde(default)]
    pub project: Option<PathBuf>,
}

impl SessionOpts {
    /// A session of the user with the defaults of this agent definition.
    pub fn new(agent: AgentId) -> Self {
        Self {
            agent,
            model: None,
            parent: None,
            cwd: None,
            effort: None,
            mode: Mode::default(),
            project: None,
        }
    }
}

/// The directories in a directory, on the machine of the agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing {
    /// Absolute, and without links.
    pub path: PathBuf,
    pub parent: Option<PathBuf>,
    /// Sorted, also the hidden ones. Links to directories are in it.
    pub names: Vec<String>,
    /// There are more than [`MAX_NAMES`].
    pub is_cut: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParentTurn {
    pub session: SessionId,
    pub turn: TurnId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: SessionId,
    pub agent: AgentId,
    /// The model that the next turn uses. `None` when neither the session nor the
    /// agent definition names one and there is no default.
    pub model: Option<ModelId>,
    pub parent: Option<ParentTurn>,
    pub cwd: PathBuf,
    /// The directory that the session counts to, see [`SessionOpts::project`].
    pub project: PathBuf,
    /// The name that the user gave it. Without one, the start of the first user message.
    pub title: String,
    pub state: SessionState,
    pub last_seq: Seq,
    /// The time of the last event, whatever it is.
    pub updated_at: Timestamp,
    /// An archived session is still in the lists. The client decides whether to show it.
    pub archived: bool,
    pub effort: Option<Effort>,
    pub mode: Mode,
    /// How the last turn ended. `None` before the first turn has ended.
    pub outcome: Option<Outcome>,
    /// The time of the last event of a turn. A new name does not change it, so lists
    /// are sorted by it.
    pub active_at: Timestamp,
}

/// How a turn ended, without the reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Completed,
    Cancelled,
    Failed,
}

impl From<&TurnOutcome> for Outcome {
    fn from(outcome: &TurnOutcome) -> Self {
        match outcome {
            TurnOutcome::Completed => Self::Completed,
            TurnOutcome::Cancelled { .. } => Self::Cancelled,
            TurnOutcome::Failed { .. } => Self::Failed,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Idle,
    Running,
    WaitingApproval,
}

/// Where the next page of `list_sessions` starts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCursor {
    pub active_at: Timestamp,
    pub id: SessionId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionPage {
    pub sessions: Vec<SessionInfo>,
    /// `None` on the last page.
    pub next: Option<SessionCursor>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentInfo {
    pub id: AgentId,
    pub description: String,
    pub model: Option<ModelId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserInput {
    pub text: String,
}

/// What `prompt` does when the session runs a turn. Without a running turn, all three
/// start one at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhenBusy {
    /// Returns [`AgentError::SessionBusy`].
    Reject,
    /// The input waits. When the turn is completed, the oldest input that waits starts
    /// the next one.
    Queue,
    /// The input goes into the conversation of the running turn, before the next call of
    /// the model. It stops neither a tool nor a reply. When the turn ends first, it is
    /// handled like [`WhenBusy::Queue`].
    Steer,
}

/// What became of a `prompt`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Prompted {
    Turn(TurnId),
    Queued(QueuedId),
}

impl Prompted {
    /// The turn that the input started or went into. `None` while it waits.
    pub fn turn(self) -> Option<TurnId> {
        match self {
            Self::Turn(turn) => Some(turn),
            Self::Queued(_) => None,
        }
    }
}

/// The answer to an approval request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", from = "AnswerInLog")]
pub enum Answer {
    Approve {
        /// Calls like this one are not asked about again.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remember: Option<Remember>,
    },
    Reject {
        /// What the model should do instead. It gets this as the reason.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
}

impl Answer {
    /// Allows this one call.
    pub const fn approve() -> Self {
        Self::Approve { remember: None }
    }

    /// Without a word for the model.
    pub const fn reject() -> Self {
        Self::Reject { note: None }
    }

    pub fn is_approve(&self) -> bool {
        matches!(self, Self::Approve { .. })
    }
}

/// Logs from before the answer had fields have only its name.
#[derive(Deserialize)]
#[serde(untagged)]
enum AnswerInLog {
    Name(AnswerName),
    Whole(AnswerFields),
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum AnswerName {
    Approve,
    Reject,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum AnswerFields {
    Approve {
        #[serde(default)]
        remember: Option<Remember>,
    },
    Reject {
        #[serde(default)]
        note: Option<String>,
    },
}

impl From<AnswerInLog> for Answer {
    fn from(answer: AnswerInLog) -> Self {
        match answer {
            AnswerInLog::Name(AnswerName::Approve) => Self::approve(),
            AnswerInLog::Name(AnswerName::Reject) => Self::reject(),
            AnswerInLog::Whole(AnswerFields::Approve { remember }) => Self::Approve { remember },
            AnswerInLog::Whole(AnswerFields::Reject { note }) => Self::Reject { note },
        }
    }
}

/// A rule to keep, and for how long.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remember {
    /// One of the `offers` of the request.
    pub rule: Rule,
    pub scope: RuleScope,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleScope {
    /// Only this session. The rule is in its log and nowhere else.
    Session,
    /// Also the later sessions of the same directory. The rule is in a file on the
    /// machine of the agent.
    Directory,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RuleId(pub String);

/// A rule for all sessions of a directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredRule {
    pub id: RuleId,
    pub dir: PathBuf,
    pub rule: Rule,
}

/// What a subscription to a session delivers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionItem {
    Durable {
        seq: Seq,
        /// When the event was written.
        at: Timestamp,
        event: SessionEvent,
    },
    Live(LiveEvent),
    /// The durable events up to now were delivered. It carries the reply in progress,
    /// if there is one. It also comes after live events were lost.
    Snapshot(Option<ReplySnapshot>),
    /// The cursor does not fit the log. The client drops what it knows about the
    /// session. All events follow from the start. When the session was deleted, the
    /// subscription ends here.
    Reset,
}

/// The reply in progress, up to now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplySnapshot {
    pub turn: TurnId,
    /// Counts the replies of the turn from 0.
    pub reply: u32,
    /// Counts the attempts for this reply from 0.
    pub attempt: u32,
    /// The next delta starts at `text.len()`. The reasoning of the reply is not here:
    /// a subscriber that comes late shows it from where it is now.
    pub text: String,
}

/// What `watch_sessions` delivers.
// The large variant is by far the most common one, so a box would not save anything.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionListItem {
    /// One entry of the snapshot, or a session that was made or changed later.
    Session(SessionInfo),
    /// The snapshot is complete. The client drops the sessions that were not in it. If
    /// changes were lost, another snapshot follows.
    SnapshotEnd,
    /// The session was deleted.
    Removed(SessionId),
}

pub type EventStream = BoxStream<'static, SessionItem>;
pub type SessionListStream = BoxStream<'static, SessionListItem>;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentError {
    #[error("there is no such {0}")]
    NotFound(String),
    #[error("the request key was already used for a different request")]
    KeyConflict,
    #[error("the session is running a turn")]
    SessionBusy,
    #[error("the agent definition `{0}` is not available")]
    AgentUnavailable(AgentId),
    #[error("the turn that opened this session has ended")]
    SessionClosed,
    #[error("the input is larger than {MAX_INPUT_BYTES} bytes")]
    TooLarge,
    #[error("there is no model: name one in the session, the agent definition or the settings")]
    NoModel,
    #[error("the working directory cannot be used: {0}")]
    InvalidCwd(String),
    #[error("choose a working directory: this agent has no default")]
    NoDirectory,
    #[error("the approval request was already answered")]
    AlreadyResolved(Answer),
    #[error("{MAX_QUEUE} inputs already wait for this session")]
    QueueFull,
    /// The input waited, and went back to the user before a turn took it.
    #[error("this input was taken out of the queue")]
    Unqueued,
    #[error("the model has no reasoning effort `{0}`")]
    InvalidEffort(Effort),
    #[error("the answer cannot be used: {0}")]
    InvalidAnswer(String),
    #[error("the title cannot be used: {0}")]
    InvalidTitle(String),
    /// This server does not do this for this client.
    #[error("{0}")]
    Refused(String),
    #[error("the log of the session is shorter than the cursor")]
    CursorAhead,
    /// The log could not be read or written, or the agent plugin is being unloaded.
    #[error("{0}")]
    Internal(String),
    /// The connection to the server failed.
    #[error("{0}")]
    Transport(String),
    /// The server does not offer this Service to remote clients.
    #[error("the server does not export `{0}`")]
    NotExported(String),
}

pub type Result<T, E = AgentError> = std::result::Result<T, E>;

/// Conversations, sessions and approvals. The UI and remote clients use only this.
///
/// A request that has begun is finished also when its future is dropped.
#[async_trait]
pub trait AgentService: Send + Sync {
    async fn list_agents(&self) -> Result<Vec<AgentInfo>>;
    async fn list_models(&self) -> Result<Vec<ModelInfo>>;

    async fn create_session(&self, opts: SessionOpts, key: RequestKey) -> Result<SessionId>;

    /// For a user who looks for a working directory. `None` is the default one, and the
    /// error is [`AgentError::NoDirectory`] when there is none. A path is like
    /// [`SessionOpts::cwd`].
    async fn list_directories(&self, path: Option<PathBuf>) -> Result<Listing>;

    /// The sessions from the newest `active_at` to the oldest. `limit` is at most
    /// [`MAX_PAGE`].
    async fn list_sessions(&self, after: Option<SessionCursor>, limit: u32) -> Result<SessionPage>;

    /// All sessions, then every change.
    async fn watch_sessions(&self) -> Result<SessionListStream>;

    /// The model and the reasoning effort of the next turns. No model goes back to the
    /// model of the agent definition, and no effort leaves it to the provider.
    async fn set_model(
        &self,
        session: SessionId,
        model: Option<ModelId>,
        effort: Option<Effort>,
    ) -> Result<()>;

    /// Can be changed during a turn. The next call of a tool has the new mode.
    async fn set_mode(&self, session: SessionId, mode: Mode) -> Result<()>;

    /// Starts a turn, or puts the input into the queue when a turn runs and `busy` says
    /// so. Returns when that is in the log.
    async fn prompt(
        &self,
        session: SessionId,
        input: UserInput,
        key: RequestKey,
        busy: WhenBusy,
    ) -> Result<Prompted>;

    /// Takes an input out of the queue. One that is not there any more is no error.
    async fn unqueue(&self, session: SessionId, queued: QueuedId) -> Result<()>;

    /// Asks a turn to end. `TurnEnded` follows in the log. The inputs that wait go back
    /// to the user.
    async fn cancel(&self, turn: TurnId) -> Result<()>;

    /// `None` goes back to the start of the first user message.
    async fn rename_session(&self, session: SessionId, title: Option<String>) -> Result<()>;

    async fn set_archived(&self, session: SessionId, archived: bool) -> Result<()>;

    /// Removes a session with its child sessions and its long tool outputs. It cannot be
    /// undone. A session that does not exist is no error.
    async fn delete_session(&self, session: SessionId) -> Result<()>;

    /// The rules for all sessions of a directory. `None` lists them for every directory.
    async fn list_rules(&self, dir: Option<PathBuf>) -> Result<Vec<StoredRule>>;

    async fn remove_rule(&self, rule: RuleId) -> Result<()>;

    async fn list_providers(&self) -> Result<Vec<ProviderInfo>>;

    /// Puts the key of a provider on the machine of the agent, or removes it with
    /// `None`. The next model call uses it.
    async fn set_api_key(&self, provider: ProviderId, key: Option<Secret>) -> Result<()>;

    /// Answers an approval request.
    async fn respond(&self, session: SessionId, approval: ApprovalId, answer: Answer)
    -> Result<()>;

    /// The events after `after`, then the new ones. `None` starts at the beginning.
    async fn subscribe(&self, session: SessionId, after: Option<Seq>) -> Result<EventStream>;
}

/// An agent: a system prompt, a model and a set of tools.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDef {
    pub id: AgentId,
    pub description: String,
    /// Keep out what changes, for example the date. A change makes the prompt cache and
    /// some earlier reasoning useless.
    pub system_prompt: String,
    /// `None` uses the default model.
    #[serde(default)]
    pub model: Option<ModelId>,
    pub tools: ToolFilter,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RegisterError {
    #[error("there is already an agent definition `{0}`")]
    Duplicate(AgentId),
    #[error(transparent)]
    Core(#[from] mh_core::Error),
}

pub trait AgentRegistry: Send + Sync {
    /// The definition is removed when the scope of `ctx` ends. The running turns of its
    /// sessions are cancelled then.
    fn register(&self, ctx: &Context, def: AgentDef) -> Result<(), RegisterError>;
    fn list(&self) -> Vec<AgentInfo>;
}

/// A call that waits for the user.
#[derive(Clone, Debug, PartialEq)]
pub struct ApprovalRequest {
    pub session: SessionId,
    pub turn: TurnId,
    pub call: ToolCall,
    pub parent: Option<ToolCallId>,
    /// The rules that the user can keep with the answer. The UI shows a button for each.
    pub offers: Vec<Rule>,
}

#[async_trait]
pub trait Approvals: Send + Sync {
    /// Writes the request to the log and waits for the answer of the user.
    ///
    /// Returns an error when the turn has ended or ends before there is an answer.
    /// That is not a rejection by the user.
    async fn request(&self, request: ApprovalRequest) -> Result<Answer>;
}

/// `turn.end`: a turn is over, and its end is about to be written to the log. Who reads
/// `TurnEnded` in the log can count on it that the handlers of this event are done.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnEnd {
    pub session: SessionId,
    pub turn: TurnId,
    pub outcome: Outcome,
}

impl Event for TurnEnd {
    const NAME: &'static str = "turn.end";
    type Mode = Notification;
}

/// `context.build`: a model is about to be called.
///
/// A handler that adds something should add it at the end of `messages`. Handlers can
/// change earlier messages too, but then the prompt cache does not match any more, and
/// some models lose their earlier reasoning.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContextBuild {
    pub session: SessionId,
    pub agent: AgentId,
    pub turn: TurnId,
    pub messages: Vec<Message>,
}

impl Event for ContextBuild {
    const NAME: &'static str = "context.build";
    type Mode = Interception;
}
