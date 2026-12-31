//! What the agent of the session on the screen plans to do, and the tasks that it gave
//! to other agents.

mod plan;
mod view;

use contract_agent::AgentService;
use contract_ui::{Slot, UiShell};
use mh_core::{Manifest, Plugin, async_trait};
use ui_native_api::{ViewFactory, ViewHost, ViewInfo, follow};

use crate::view::Tasks;

/// The name of the view, for `reveal`.
pub const VIEW: &str = "tasks";

pub struct UiTasks;

#[async_trait]
impl Plugin for UiTasks {
    fn manifest(&self) -> Manifest {
        Manifest::new("ui-tasks")
            .requires::<dyn AgentService>()
            .requires::<dyn UiShell>()
            .requires::<dyn ViewHost>()
    }

    async fn apply(&self, ctx: mh_core::Context) -> anyhow::Result<()> {
        let agent = ctx.require::<dyn AgentService>()?;
        let shell = ctx.require::<dyn UiShell>()?;
        let views = ctx.require::<dyn ViewHost>()?;
        // The titles and the states of the sessions that do the tasks.
        let list = agent.clone();
        let sessions = follow(&ctx, move || {
            let list = list.clone();
            async move { list.watch_sessions().await }
        });
        let plugin = ctx.clone();
        let view = ViewFactory::new(move |window, cx| {
            Tasks::new(plugin, agent, shell, sessions, window, cx)
        });
        let info = ViewInfo::new(VIEW, "Tasks");
        views.add_view(&ctx, Slot::SidebarRight, info, view)?;
        Ok(())
    }
}
