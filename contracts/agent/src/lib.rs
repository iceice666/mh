//! Sessions, turns, approvals, agent definitions and the session events.
//!
//! The log of a session is the only truth. The agent loop, the UI and remote clients
//! all derive their state from it. The specification is `plans/agent.md`.

mod event;

use std::path::PathBuf;

use async_trait::async_trait;
pub use contract_llm::{Message, ModelId, ModelInfo, Usage};
pub use contract_session::{AgentId, ApprovalId, Seq, SessionId, Timestamp, ToolCallId, TurnId};
pub use contract_tools::{ToolCall, ToolFilter};
use futures_util::stream::BoxStream;
use mh_core::{Context, Event, Interception};
use serde::{Deserialize, Serialize};

pub use crate::event::{InvalidEvent, LiveEvent, SessionEvent, SubsessionOutcome, TurnOutcome};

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

/// Chosen by the client. A request that is sent again with the same key has no second
/// effect.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RequestKey(pub String);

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
    /// The start of the first user message.
    pub title: String,
    pub state: SessionState,
    pub last_seq: Seq,
    pub updated_at: Timestamp,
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
    pub updated_at: Timestamp,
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

/// The answer to an approval request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Approve,
    Reject,
}

/// What a subscription to a session delivers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionItem {
    Durable {
        seq: Seq,
        event: SessionEvent,
    },
    Live(LiveEvent),
    /// The durable events up to now were delivered. It carries the reply in progress,
    /// if there is one. It also comes after live events were lost.
    Snapshot(Option<ReplySnapshot>),
    /// The cursor does not fit the log. The client drops what it knows about the
    /// session. All events follow from the start.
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
    /// The next delta starts at `text.len()`.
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

    /// The sessions from the newest `updated_at` to the oldest. `limit` is at most
    /// [`MAX_PAGE`].
    async fn list_sessions(&self, after: Option<SessionCursor>, limit: u32) -> Result<SessionPage>;

    /// All sessions, then every change.
    async fn watch_sessions(&self) -> Result<SessionListStream>;

    /// `None` goes back to the model of the agent definition.
    async fn set_model(&self, session: SessionId, model: Option<ModelId>) -> Result<()>;

    /// Starts a turn and returns when it is in the log.
    async fn prompt(&self, session: SessionId, input: UserInput, key: RequestKey)
    -> Result<TurnId>;

    /// Asks a turn to end. `TurnEnded` follows in the log.
    async fn cancel(&self, turn: TurnId) -> Result<()>;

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
}

#[async_trait]
pub trait Approvals: Send + Sync {
    /// Writes the request to the log and waits for the answer of the user.
    ///
    /// Returns an error when the turn has ended or ends before there is an answer.
    /// That is not a rejection by the user.
    async fn request(&self, request: ApprovalRequest) -> Result<Answer>;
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
