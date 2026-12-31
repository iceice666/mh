//! The conversation, the input and the approvals.

mod chat;
mod choice;
mod directory;
#[cfg(any(test, feature = "measure"))]
#[doc(hidden)]
pub mod frames;
mod permissions;
mod row;
mod send;
mod transcript;
mod tree;

use contract_agent::AgentService;
use contract_ui::{Slot, UiShell};
use contract_workspace::WorkspaceService;
use mh_core::{Context, Manifest, Plugin, async_trait};
use ui_native_api::{ViewFactory, ViewHost, ViewInfo};

use crate::chat::Chat;
use crate::choice::Choices;
use crate::permissions::Permissions;

pub struct UiChat;

#[async_trait]
impl Plugin for UiChat {
    fn manifest(&self) -> Manifest {
        Manifest::new("ui-chat")
            .requires::<dyn AgentService>()
            .requires::<dyn WorkspaceService>()
            .requires::<dyn UiShell>()
            .requires::<dyn ViewHost>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let agent = ctx.require::<dyn AgentService>()?;
        let files = ctx.require::<dyn WorkspaceService>()?;
        let shell = ctx.require::<dyn UiShell>()?;
        let views = ctx.require::<dyn ViewHost>()?;
        let choices = Choices::load(shell.clone());

        let (plugin, for_view, chosen) = (ctx.clone(), agent.clone(), choices.clone());
        let to = shell.clone();
        let view = ViewFactory::new(move |window, cx| {
            Chat::new(plugin, for_view, files, to, chosen, window, cx)
        });
        let info = ViewInfo::new("chat", "Conversation");
        views.add_view(&ctx, Slot::WorkspaceTabs, info, view)?;

        let plugin = ctx.clone();
        let page =
            ViewFactory::new(move |_, cx| Permissions::new(plugin, agent, shell, choices, cx));
        let info = ViewInfo::new("settings.permissions", "Permissions").in_group("Agent");
        views.add_view(&ctx, Slot::Settings, info, page)?;
        Ok(())
    }
}
