//! What plugins add to the window without knowing the GUI library.
//!
//! The specification is `plans/ui.md`.

use async_trait::async_trait;
use contract_session::SessionId;
use futures_util::stream::BoxStream;
use mh_core::{Callback, Context};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::watch;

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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataContribution {
    Command(Command),
    StatusItem(StatusItem),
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
