//! The tool registry, one tool call, and the events around it.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use contract_session::{AgentId, SessionId, ToolCallId, TurnId};
use mh_core::{
    Callback, CancellationToken, Context, Event, Interception, Notification, RejectCause, Rejected,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

/// The name of the Service in the config, in JS and in RPC.
pub const TOOL_REGISTRY: &str = "tools.registry";

/// The priority of `approval-default` for [`ToolBefore`]. The default is 0, so it sees
/// the call after all other handlers changed it.
pub const APPROVAL_PRIORITY: i32 = 1000;

/// The deepest nesting of the arguments of a call. The log cannot take any depth.
pub const MAX_DEPTH: usize = 64;

/// One call of a tool, by the model or by another tool.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// Unique among the calls of a turn that run at the same time.
    pub id: ToolCallId,
    pub name: String,
    pub arguments: Value,
}

impl ToolCall {
    /// A hash of the name and the arguments.
    pub fn digest(&self) -> CallDigest {
        let mut hash = Sha256::new();
        hash.update((self.name.len() as u64).to_le_bytes());
        hash.update(self.name.as_bytes());
        hash.update(self.arguments.to_string().as_bytes());
        CallDigest(format!("{:x}", hash.finalize()))
    }

    /// Whether the arguments are nested more than [`MAX_DEPTH`] levels.
    pub fn is_too_deep(&self) -> bool {
        fn depth(value: &Value) -> usize {
            match value {
                Value::Array(items) => 1 + items.iter().map(depth).max().unwrap_or(0),
                Value::Object(fields) => 1 + fields.values().map(depth).max().unwrap_or(0),
                _ => 0,
            }
        }
        depth(&self.arguments) > MAX_DEPTH
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CallDigest(String);

/// What the model gets back. A failure of the tool itself is an output with
/// `is_error`, not a [`CallError`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutput {
    pub content: String,
    #[serde(default)]
    pub is_error: bool,
    /// The id of the whole output, when `content` was cut. `read_output` takes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full: Option<OutputId>,
}

impl ToolOutput {
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            full: None,
        }
    }

    pub fn error(content: impl Into<String>) -> Self {
        Self {
            is_error: true,
            ..Self::ok(content)
        }
    }
}

/// Names an output that was too large for the log.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct OutputId(pub String);

/// Which tools an agent can use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolFilter {
    All,
    Only(Vec<String>),
}

impl ToolFilter {
    pub fn allows(&self, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Only(names) => names.iter().any(|n| n == name),
        }
    }
}

/// Takes the output of a tool while it still runs.
#[derive(Clone)]
pub struct ProgressSink(Arc<dyn Fn(String) + Send + Sync>);

impl ProgressSink {
    pub fn new(sink: impl Fn(String) + Send + Sync + 'static) -> Self {
        Self(Arc::new(sink))
    }

    pub fn send(&self, text: impl Into<String>) {
        (self.0)(text.into());
    }
}

impl fmt::Debug for ProgressSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProgressSink")
    }
}

/// Where a call comes from. Every call gets it, so a tool does not look up sessions.
#[derive(Clone, Debug)]
pub struct ToolCx {
    pub session: SessionId,
    pub agent: AgentId,
    pub turn: TurnId,
    /// Resolved when the session was made: no symlink is left in it.
    pub cwd: PathBuf,
    /// The tools that this agent can use.
    pub allowed: ToolFilter,
    /// Cancelled when the turn is.
    pub cancel: CancellationToken,
    pub progress: ProgressSink,
    /// The call that made this one. `None` means that the model did.
    pub parent: Option<ToolCallId>,
}

pub struct ToolDef {
    pub name: String,
    pub description: String,
    /// A JSON Schema.
    pub parameters: Value,
    /// A call with a side effect needs an approval.
    pub side_effect: bool,
    pub run: Callback<(ToolCall, ToolCx), ToolOutput>,
}

/// A tool as the model sees it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolInfo {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub side_effect: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CallError {
    /// The tool is not in the list of the agent, or there is no such tool.
    #[error("this agent has no tool `{0}`")]
    NotAllowed(String),
    /// `tool.before` was rejected, or nobody approved the call.
    #[error("{0}")]
    Rejected(Rejected),
    /// The plugin of the tool was unloaded, or the tool panicked.
    #[error("the tool `{0}` stopped working during the call")]
    Gone(String),
}

impl CallError {
    /// Whether the model gets this as the result of the call. Otherwise something is
    /// wrong with a handler, and the turn must fail.
    pub fn is_for_the_model(&self) -> bool {
        !matches!(self, Self::Rejected(r) if !matches!(r.cause, RejectCause::Handler(_)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RegisterError {
    #[error("there is already a tool named `{0}`")]
    Duplicate(String),
    #[error(transparent)]
    Core(#[from] mh_core::Error),
}

#[async_trait]
pub trait ToolRegistry: Send + Sync {
    /// The tool is removed when the scope of `ctx` ends.
    fn register(&self, ctx: &Context, tool: ToolDef) -> Result<(), RegisterError>;

    /// The tools that `filter` allows, sorted by name.
    fn list(&self, filter: &ToolFilter) -> Vec<ToolInfo>;

    /// One whole call: the events, the approval, the tool, and the cut of a long
    /// output. The agent loop and other tools both come in here. A tool that calls
    /// another one sets `cx.parent` to the id of its own call.
    ///
    /// Dropping the returned future cancels the call.
    async fn call(&self, call: ToolCall, cx: ToolCx) -> Result<ToolOutput, CallError>;
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Approval {
    #[default]
    Undecided,
    /// `digest` is the hash of the call that was approved.
    Approved { by: String, digest: CallDigest },
}

/// `tool.before`: a tool is about to run. Handlers can change `call`, approve it, or
/// reject it. Changes of the other fields have no effect.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolBefore {
    pub session: SessionId,
    pub agent: AgentId,
    pub turn: TurnId,
    pub call: ToolCall,
    pub parent: Option<ToolCallId>,
    pub side_effect: bool,
    #[serde(default)]
    pub approval: Approval,
}

impl ToolBefore {
    /// Approves the call as it is now. A later change makes the approval invalid.
    pub fn approve(&mut self, by: impl Into<String>) {
        self.approval = Approval::Approved {
            by: by.into(),
            digest: self.call.digest(),
        };
    }

    /// Whether the call as it is now was approved.
    pub fn is_approved(&self) -> bool {
        matches!(&self.approval, Approval::Approved { digest, .. } if *digest == self.call.digest())
    }
}

impl Event for ToolBefore {
    const NAME: &'static str = "tool.before";
    type Mode = Interception;
}

/// `tool.after`: a tool has run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolAfter {
    pub session: SessionId,
    pub agent: AgentId,
    pub turn: TurnId,
    pub call: ToolCall,
    pub parent: Option<ToolCallId>,
    pub output: ToolOutput,
}

impl Event for ToolAfter {
    const NAME: &'static str = "tool.after";
    type Mode = Notification;
}
