//! The changes in the working directory of a session: what changed, the lines, and
//! what the user does with them. Also the branch in the title bar, and the settings
//! page with the worktrees that mh made.

mod branch;
mod patch;
mod review;
mod worktrees;

use contract_agent::AgentService;
use contract_ui::{Slot, UiShell};
use contract_workspace::WorkspaceService;
use mh_core::{Manifest, Plugin, async_trait};
use ui_native_api::{ViewFactory, ViewHost, ViewInfo, follow};

use crate::branch::Branch;
use crate::review::Review;
use crate::worktrees::Worktrees;

/// The name of the view, for `reveal`.
pub const VIEW: &str = "review";

pub struct UiReview;

#[async_trait]
impl Plugin for UiReview {
    fn manifest(&self) -> Manifest {
        Manifest::new("ui-review")
            .requires::<dyn AgentService>()
            .requires::<dyn WorkspaceService>()
            .requires::<dyn UiShell>()
            .requires::<dyn ViewHost>()
    }

    async fn apply(&self, ctx: mh_core::Context) -> anyhow::Result<()> {
        let agent = ctx.require::<dyn AgentService>()?;
        let files = ctx.require::<dyn WorkspaceService>()?;
        let shell = ctx.require::<dyn UiShell>()?;
        let views = ctx.require::<dyn ViewHost>()?;
        // The end of a turn is in the list of the sessions. Each view follows it on its
        // own: they come and go on their own.
        let sessions = || {
            let agent = agent.clone();
            follow(&ctx, move || {
                let agent = agent.clone();
                async move { agent.watch_sessions().await }
            })
        };

        let items = sessions();
        let (plugin, service, to) = (ctx.clone(), files.clone(), shell.clone());
        let for_badge = views.clone();
        let review = ViewFactory::new(move |window, cx| {
            Review::new(plugin, service, to, for_badge, items, window, cx)
        });
        let info = ViewInfo::new(VIEW, "Review");
        views.add_view(&ctx, Slot::SidebarRight, info, review)?;

        let items = sessions();
        let (plugin, service, to) = (ctx.clone(), files.clone(), shell.clone());
        let branch = ViewFactory::new(move |_, cx| Branch::new(plugin, service, to, items, cx));
        let info = ViewInfo::new("review.branch", "Branch").at_end();
        views.add_view(&ctx, Slot::Titlebar, info, branch)?;

        let plugin = ctx.clone();
        let page = ViewFactory::new(move |_, cx| Worktrees::new(plugin, agent, files, shell, cx));
        let info = ViewInfo::new("settings.worktrees", "Worktrees").in_group("The agent");
        views.add_view(&ctx, Slot::Settings, info, page)?;
        Ok(())
    }
}
