//! What plugins add to the window without knowing the GUI library.
//!
//! The specification is `plans/ui.md`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use async_trait::async_trait;
use contract_session::{Seq, SessionId};
use futures_util::stream::BoxStream;
use mh_core::{Callback, Context};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{broadcast, watch};

/// The names of the Services in the config, in JS and in RPC.
pub const UI_SHELL: &str = "ui.shell";
pub const UI_REGISTRY: &str = "ui.registry";
pub const UI_FEED: &str = "ui.feed";

/// A place in the window for a view.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Slot {
    Titlebar,
    SidebarLeft,
    WorkspaceTabs,
    SidebarRight,
    PanelBottom,
    Statusbar,
    /// The pages of the settings. They cover the other slots while they are open.
    Settings,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ContributionId(pub String);

/// What the user asked for. It goes to the plugin that added the command or the item.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Action {
    pub id: String,
    #[serde(default)]
    pub payload: Value,
    /// The session that the user looked at. The window fills it in.
    #[serde(default)]
    pub session: Option<SessionId>,
}

impl Action {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            payload: Value::Null,
            session: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Command {
    /// A name that stays the same, like `sessions.new`. The user can give another
    /// shortcut only to a command that has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub title: String,
    /// Like `secondary-shift-l`. `secondary` is Command on macOS and Ctrl elsewhere.
    pub shortcut: Option<String>,
    pub action: Action,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StatusItem {
    pub text: String,
    /// What a click does.
    pub action: Option<Action>,
}

/// A tab in the bottom panel. Updates replace its contents under the same contribution id.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Panel {
    pub title: String,
    pub children: Vec<Component>,
}

/// The complete catalog available to a plugin, including one on another machine.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum Component {
    Heading { text: String },
    Text { text: String },
    Divider,
    Button { label: String, action: Action },
}

impl Panel {
    pub fn validate(&self) -> Result<(), String> {
        if self.title.trim().is_empty() {
            return Err("a panel needs a title".into());
        }
        if self.children.len() > 256 {
            return Err("a panel can contain at most 256 components".into());
        }
        for child in &self.children {
            if let Component::Button { label, action } = child
                && (label.trim().is_empty() || action.id.trim().is_empty())
            {
                return Err("a button needs a label and an action id".into());
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataContribution {
    Command(Command),
    StatusItem(StatusItem),
    Panel(Panel),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Contribution {
    pub id: ContributionId,
    /// The plugin that added it. It decides the order.
    pub plugin: String,
    pub item: DataContribution,
}

/// What an action did: a text for the user, if there is something to say, or why it
/// failed.
pub type ActionResult = Result<Option<String>, String>;
pub type OnAction = Callback<Action, ActionResult>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum UiError {
    #[error("this command does not exist any more")]
    NotFound,
    /// The plugin was stopped while the action ran.
    #[error("the plugin of this command was stopped")]
    Stopped,
    #[error("{0}")]
    Failed(String),
    /// The connection to the server failed.
    #[error("{0}")]
    Transport(String),
    /// The server does not offer this Service to remote clients.
    #[error("the server does not export `{0}`")]
    NotExported(String),
}

/// Something for the input of a conversation, from another plugin of the window.
#[derive(Clone, Debug, PartialEq)]
pub enum Insert {
    Text(String),
    /// The path of a file.
    File(PathBuf),
    /// The working directory for a new session, so `session` is `None` with it.
    Directory(PathBuf),
    /// What the user says about some lines of a file.
    Comment {
        path: PathBuf,
        /// The first and the last line, counted from 1.
        lines: (u32, u32),
        text: String,
    },
}

/// Something that the user should know about a session that is not on the screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alert {
    pub kind: AlertKind,
    pub session: SessionId,
    /// The title of the session.
    pub title: String,
    /// What happened. Nothing of the conversation: it can show on a locked screen.
    pub body: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertKind {
    /// A call waits for an answer.
    NeedsYou,
    Done,
    Failed,
}

/// The model that a new session starts with. The names are the ones of the agent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelChoice {
    /// The selected agent. `None` is the default agent.
    pub agent: Option<String>,
    /// Like `openai/gpt-6-luna`. `None` is the default model of the agent.
    pub model: Option<String>,
    /// The chosen reasoning effort, like `medium`. `None` lets the picker preselect a level.
    pub effort: Option<String>,
}

/// The settings of the window, from `window.toml`. They belong to the machine of the
/// window, whatever machine the agent runs on.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Prefs {
    pub general: General,
    pub appearance: Appearance,
    /// The name of a command, and the keys for it. An empty text takes the shortcut
    /// away.
    pub shortcuts: BTreeMap<String, String>,
    pub notifications: Notifications,
    pub models: Models,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct General {
    /// Shows the session of the last time when the window opens.
    pub restore_session: bool,
    /// What Enter does while a turn runs. The other one is `secondary-enter`.
    pub enter_while_busy: WhileBusy,
}

impl Default for General {
    fn default() -> Self {
        Self {
            restore_session: true,
            enter_while_busy: WhileBusy::Queue,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhileBusy {
    /// The message waits for the end of the turn.
    #[default]
    Queue,
    /// The message goes into the turn.
    Steer,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Appearance {
    pub theme: ThemeChoice,
    /// In pixels. `None` is the size of the theme.
    pub font_size: Option<f32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeChoice {
    /// Like the system, also when it changes.
    #[default]
    System,
    Light,
    Dark,
}

/// Which alerts become a notification of the system.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Notifications {
    pub needs_you: bool,
    pub done: bool,
    pub failed: bool,
}

impl Default for Notifications {
    fn default() -> Self {
        Self {
            needs_you: true,
            done: true,
            failed: true,
        }
    }
}

impl Notifications {
    pub fn wants(&self, kind: AlertKind) -> bool {
        match kind {
            AlertKind::NeedsYou => self.needs_you,
            AlertKind::Done => self.done,
            AlertKind::Failed => self.failed,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Models {
    /// The models that the menu leaves out, as `provider/model`.
    pub hidden: Vec<String>,
}

/// For plugins on the side of the window.
pub trait UiShell: Send + Sync {
    /// It is removed when the scope of `ctx` ends.
    fn contribute(
        &self,
        ctx: &Context,
        item: DataContribution,
        on_action: OnAction,
    ) -> mh_core::Result<ContributionId>;
    /// Removes it earlier.
    fn remove(&self, id: &ContributionId);

    /// Shows a text for a moment.
    fn notify(&self, text: String);

    /// The session that the user looks at. `None` is a new one that does not exist yet.
    fn session(&self) -> watch::Receiver<Option<SessionId>>;
    fn show_session(&self, session: Option<SessionId>);

    /// Shows a session with one message of it in view: `seq` is the number of the
    /// event of the message. A number that is no message only shows the session.
    fn show_message(&self, session: SessionId, seq: Seq);
    /// What [`show_message`](Self::show_message) is called with from now on, for the
    /// plugin that shows the conversation.
    fn shown_messages(&self) -> broadcast::Receiver<(SessionId, Seq)>;

    /// Brings the tasks view to the front with this background command in view.
    fn show_job(&self, job: String);
    /// What [`show_job`](Self::show_job) sends, for the plugin that shows the jobs.
    fn shown_jobs(&self) -> broadcast::Receiver<String>;

    /// Opens the side or the panel that has the view with this name, and brings the
    /// view to the front. Does nothing when there is no such view.
    fn reveal(&self, name: &str);

    /// Gives something to the input of a conversation. It goes with the next message
    /// of `session`.
    fn insert(&self, session: Option<SessionId>, item: Insert);
    fn inserts(&self) -> broadcast::Receiver<(Option<SessionId>, Insert)>;

    /// The settings of the window. A change arrives here, whoever made it.
    fn prefs(&self) -> watch::Receiver<Prefs>;
    /// Changes the settings and writes them to `window.toml`.
    fn set_prefs(&self, prefs: Prefs);

    /// The model of the next new session: what the user chose last, in the conversation
    /// or in the settings. The plugin of the conversation keeps it, and follows it.
    fn model(&self) -> watch::Receiver<ModelChoice>;
    fn set_model(&self, choice: ModelChoice);

    /// What a plugin keeps about the window between two starts, in `window.json`. Each
    /// plugin has one key. Each [`place`](Self::place) has its own state.
    fn state(&self, key: &str) -> Option<Value>;
    fn set_state(&self, key: &str, value: Value);

    /// The machine whose sessions the window shows: the name of the server, or an empty
    /// text for the agent in this process and for the server of the profile.
    ///
    /// When it changes, the session on the screen is `None`, and [`state`](Self::state)
    /// gives what was kept for the new place. A plugin that keeps state reads it again
    /// then, and writes nothing of the place of before.
    fn place(&self) -> watch::Receiver<String>;
    /// How the window calls the machine of [`place`](Self::place): `This Mac` for the
    /// agent in this process, and the name of the server for another one.
    fn machine(&self) -> String;

    /// Tells the user about a session. The window decides how: with a notification of
    /// the system when it is not in front, with one in the window when the user looks
    /// at another session, and not at all when the user looks at this one.
    fn alert(&self, alert: Alert);

    /// The commands that the window lists, each time they change: the ones of the
    /// window first, then the ones of the agent. It is the same list that the palette
    /// of `secondary-shift-p` shows.
    fn commands(&self) -> watch::Receiver<Vec<Contribution>>;
    /// Runs one of the [`commands`](Self::commands), as a click in the list would.
    /// Nothing happens for a command that is not there any more.
    fn run_command(&self, id: &ContributionId);
}

/// For plugins on the side of the agent, which can be a server without a window.
pub trait UiRegistry: Send + Sync {
    /// It is removed when the scope of `ctx` ends.
    fn add(
        &self,
        ctx: &Context,
        item: DataContribution,
        on_action: OnAction,
    ) -> mh_core::Result<ContributionId>;
    fn update(&self, id: &ContributionId, item: DataContribution) -> Result<(), UiError>;
    /// Removes it earlier.
    fn remove(&self, id: &ContributionId);
}

/// Everything in the [`UiRegistry`]: now, and again after each change. Several changes
/// can become one item.
pub type UiFeedStream = BoxStream<'static, Vec<Contribution>>;

/// The way from the [`UiRegistry`] to the window.
#[async_trait]
pub trait UiFeed: Send + Sync {
    async fn subscribe(&self) -> Result<UiFeedStream, UiError>;
    /// Returns a text for the user.
    async fn invoke(&self, id: ContributionId, action: Action) -> Result<Option<String>, UiError>;
}
