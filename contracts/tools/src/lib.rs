//! The tool registry, one tool call, and the events around it.

mod jobs;

pub use jobs::*;

use std::ffi::OsString;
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

/// What a call can change. A call with an effect needs an approval.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    None,
    /// Only files below the working directory of the session, like `write_file`.
    Files,
    /// Anything else, like `shell`.
    #[default]
    Any,
}

impl Effect {
    pub fn is_some(self) -> bool {
        self != Self::None
    }
}

/// How much the user wants to be asked. It belongs to the session. The approval plugin
/// decides what it means, and without one every call with an effect is refused in every
/// mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Every call with an effect is asked about.
    #[default]
    Ask,
    /// Calls with [`Effect::Files`] run without a question.
    AcceptEdits,
    /// The default approval plugin asks only about plugin changes.
    Full,
    /// Every call with an effect is refused.
    Plan,
}

/// Management tools belong to direct calls of the creative agent, not nested scripts.
pub const CREATIVE: &str = "creative";

pub fn is_plugin_tool(name: &str) -> bool {
    is_plugin_change(name)
        || matches!(
            name,
            "plugin_list" | "plugin_read" | "plugin_logs" | "plugin_permissions"
        )
}

/// Creative and its drafts cannot launch commands or delegate to another agent.
pub fn is_execution_tool(name: &str) -> bool {
    matches!(name, "shell" | "run_script" | "task")
        || name.starts_with("shell_")
        || name.starts_with("mcp__")
}

/// Apply this both to model tool lists and to the resolved tool after interception.
pub fn available_to(agent: &AgentId, name: &str, nested: bool) -> bool {
    if agent.as_str() == CREATIVE {
        !(is_execution_tool(name) || nested && is_plugin_tool(name))
    } else {
        !is_plugin_tool(name)
    }
}

/// Whether this tool changes plugins and requires one-time user approval.
pub fn is_plugin_change(name: &str) -> bool {
    matches!(name, "plugin_load" | "plugin_save" | "plugin_unload")
}

/// The name of the tool whose rules can have a [`Rule::prefix`], and of its argument
/// with the command.
pub const SHELL: &str = "shell";
const COMMAND: &str = "command";

/// Calls that the user allowed for the future.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rule {
    pub tool: String,
    /// Only for [`SHELL`]: how the command begins, for example `cargo test`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
}

impl Rule {
    /// Whether the rule allows this call.
    ///
    /// A command with a control character of the shell fits no rule. Otherwise
    /// `cargo test; rm -rf ~` would run with a rule for `cargo test`.
    pub fn allows(&self, call: &ToolCall) -> bool {
        if self.tool != call.name {
            return false;
        }
        if call.name != SHELL {
            return self.prefix.is_none();
        }
        let Some(command) = command_of(call) else {
            return false;
        };
        let begins = |prefix: &str| {
            let rest = command.trim_start().strip_prefix(prefix);
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t']))
        };
        !has_control(command) && self.prefix.as_deref().is_none_or(begins)
    }
}

/// The command of a call of [`SHELL`], when it has no control character of the shell.
/// Only such a command can get a rule.
pub fn plain_command(call: &ToolCall) -> Option<&str> {
    let command = command_of(call).filter(|_| call.name == SHELL)?;
    (!has_control(command)).then_some(command)
}

fn command_of(call: &ToolCall) -> Option<&str> {
    call.arguments.get(COMMAND)?.as_str()
}

/// Whether a command can run more than one program, or write to a file.
fn has_control(command: &str) -> bool {
    command.contains([';', '&', '|', '`', '<', '>', '\n', '\r']) || command.contains("$(")
}

/// The mode of a session and its rules, as they are at the moment of the question. Both
/// can change while a call runs.
#[derive(Clone)]
pub struct Policy(Arc<dyn Fn() -> (Mode, Arc<[Rule]>) + Send + Sync>);

impl Policy {
    pub fn new(now: impl Fn() -> (Mode, Arc<[Rule]>) + Send + Sync + 'static) -> Self {
        Self(Arc::new(now))
    }

    /// One that never changes.
    pub fn fixed(mode: Mode, rules: impl Into<Arc<[Rule]>>) -> Self {
        let rules = rules.into();
        Self::new(move || (mode, rules.clone()))
    }

    pub fn now(&self) -> (Mode, Arc<[Rule]>) {
        (self.0)()
    }
}

impl Default for Policy {
    /// Asks about everything.
    fn default() -> Self {
        Self::fixed(Mode::Ask, Vec::new())
    }
}

impl fmt::Debug for Policy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Policy")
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
    /// For the approval plugin, see [`ToolBefore`].
    pub policy: Policy,
}

pub struct ToolDef {
    pub name: String,
    pub description: String,
    /// A JSON Schema.
    pub parameters: Value,
    /// A call with an effect needs an approval.
    pub effect: Effect,
    /// Calls of this tool that are next to each other in one reply run at the same
    /// time. All other calls run one after the other, in the order of the reply.
    pub concurrent: bool,
    pub run: Callback<(ToolCall, ToolCx), ToolOutput>,
}

/// A tool as the model sees it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolInfo {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub effect: Effect,
    #[serde(default)]
    pub concurrent: bool,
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

    /// Removes what was kept for a session that is deleted: its outputs that were too
    /// long for the log. A registry that keeps nothing has nothing to do.
    async fn forget(&self, _session: &SessionId) {}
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
    pub effect: Effect,
    #[serde(default)]
    pub approval: Approval,
    /// The mode of the session.
    #[serde(default)]
    pub mode: Mode,
    /// What the user allowed for this session and for its directory.
    #[serde(default = "no_rules")]
    pub rules: Arc<[Rule]>,
}

fn no_rules() -> Arc<[Rule]> {
    Arc::new([])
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

/// `shell.launch`: the shell tool is about to spawn an approved command.
/// A plugin can supply a launcher without changing the approved command or the
/// working directory. This event does not run for the user's interactive terminal.
#[derive(Debug, Default)]
pub struct ShellLaunch {
    pub wrapper: Option<ShellWrapper>,
}

impl Event for ShellLaunch {
    const NAME: &'static str = "shell.launch";
    type Mode = Interception;
}

/// A program that receives `/bin/sh -c <command>` after its own arguments. It
/// should exec the shell so that output, exit status and cancellation work normally.
#[derive(Debug)]
pub struct ShellWrapper {
    pub program: PathBuf,
    pub args: Vec<OsString>,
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn call(name: &str, arguments: Value) -> ToolCall {
        ToolCall {
            id: ToolCallId::new("c"),
            name: name.to_string(),
            arguments,
        }
    }

    fn rule(tool: &str, prefix: Option<&str>) -> Rule {
        Rule {
            tool: tool.to_string(),
            prefix: prefix.map(str::to_string),
        }
    }

    #[test]
    fn a_rule_for_a_command_looks_at_its_start() {
        let test = rule(SHELL, Some("cargo test"));
        let shell = |command: &str| call(SHELL, json!({"command": command}));
        for (command, allowed) in [
            ("cargo test", true),
            ("cargo test --all", true),
            ("  cargo test\t-p x", true),
            ("cargo testing", false),
            ("cargo build", false),
            ("cargo", false),
            ("cargo test; rm -rf ~", false),
            ("cargo test && rm -rf ~", false),
            ("cargo test | sh", false),
            ("cargo test $(rm -rf ~)", false),
            ("cargo test `rm -rf ~`", false),
            ("cargo test > ~/.profile", false),
            ("cargo test < /etc/passwd", false),
            ("cargo test\nrm -rf ~", false),
        ] {
            assert_eq!(test.allows(&shell(command)), allowed, "{command:?}");
        }
        assert!(!test.allows(&call(SHELL, json!({"command": 1}))));
        assert!(!test.allows(&call("other", json!({"command": "cargo test"}))));
        assert_eq!(plain_command(&shell("ls -l")), Some("ls -l"));
        assert_eq!(plain_command(&shell("ls; ls")), None);
        assert_eq!(
            plain_command(&call("other", json!({"command": "ls"}))),
            None
        );
    }

    #[test]
    fn a_rule_for_another_tool_looks_only_at_the_name() {
        // A rule of the foreground shell does not allow a background start.
        let bg = call("shell_start", json!({"command": "cargo test"}));
        assert!(!rule(SHELL, Some("cargo test")).allows(&bg));
        assert!(!rule(SHELL, None).allows(&bg));
        let write = rule("write_file", None);
        assert!(write.allows(&call("write_file", json!({"path": "a"}))));
        assert!(!write.allows(&call("edit_file", json!({"path": "a"}))));
        // A prefix means nothing for a tool that has no command.
        let odd = rule("write_file", Some("a"));
        assert!(!odd.allows(&call("write_file", json!({"path": "a"}))));
    }
}
