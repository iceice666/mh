//! Terminals on the machine of the agent. The shells live there: the window only
//! draws what they print, and sends what the user types.

mod draw;
mod keys;
mod panel;
mod tab;

use contract_agent::AgentService;
use contract_terminal::TerminalService;
use contract_ui::{Slot, UiShell};
use mh_core::{Manifest, Plugin, async_trait};
use ui_native_api::{ViewFactory, ViewHost, ViewInfo, follow};

use crate::panel::{Panel, Services};

/// The name of the view, for `reveal`.
pub const VIEW: &str = "terminal";

pub struct UiTerminal;

#[async_trait]
impl Plugin for UiTerminal {
    fn manifest(&self) -> Manifest {
        Manifest::new("ui-terminal")
            .requires::<dyn AgentService>()
            .requires::<dyn TerminalService>()
            .requires::<dyn UiShell>()
            .requires::<dyn ViewHost>()
    }

    async fn apply(&self, ctx: mh_core::Context) -> anyhow::Result<()> {
        let services = Services {
            plugin: ctx.clone(),
            agent: ctx.require::<dyn AgentService>()?,
            terminals: ctx.require::<dyn TerminalService>()?,
            shell: ctx.require::<dyn UiShell>()?,
        };
        let views = ctx.require::<dyn ViewHost>()?;
        // A new terminal opens where the session on the screen works.
        let agent = services.agent.clone();
        let sessions = follow(&ctx, move || {
            let agent = agent.clone();
            async move { agent.watch_sessions().await }
        });
        let view = ViewFactory::new(move |_, cx| Panel::new(services, sessions, cx));
        let info = ViewInfo::new(VIEW, "Terminal");
        views.add_view(&ctx, Slot::PanelBottom, info, view)?;
        Ok(())
    }
}
