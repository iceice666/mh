//! The conversation, the input and the approvals.

mod chat;
mod directory;
mod row;
mod send;
mod transcript;

use contract_agent::AgentService;
use contract_ui::{Slot, UiShell};
use mh_core::{Context, Manifest, Plugin, async_trait};
use ui_native_api::{ViewFactory, ViewHost};

use crate::chat::Chat;

pub struct UiChat;

#[async_trait]
impl Plugin for UiChat {
    fn manifest(&self) -> Manifest {
        Manifest::new("ui-chat")
            .requires::<dyn AgentService>()
            .requires::<dyn UiShell>()
            .requires::<dyn ViewHost>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let agent = ctx.require::<dyn AgentService>()?;
        let shell = ctx.require::<dyn UiShell>()?;
        let views = ctx.require::<dyn ViewHost>()?;
        let for_view = ctx.clone();
        let view =
            ViewFactory::new(move |window, cx| Chat::new(for_view, agent, shell, window, cx));
        views.add_view(&ctx, Slot::WorkspaceTabs, view)?;
        Ok(())
    }
}
