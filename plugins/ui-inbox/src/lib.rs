//! Cross-session decisions, activity and catch-up for the native profiles.
mod model;
mod platform;
mod queue;
mod view;

use std::sync::Arc;

use contract_agent::AgentService;
use contract_ui::{Action, Command, DataContribution, Slot, UiShell};
use mh_core::{Context, Manifest, Plugin, async_trait};
use tokio::sync::watch;
use ui_native_api::{Badge, ViewFactory, ViewHost, ViewInfo};

use queue::Page;
use view::{Inbox, Navigation};

pub struct UiInbox;

struct Services {
    ctx: Context,
    agent: Arc<dyn AgentService>,
    shell: Arc<dyn UiShell>,
    views: Arc<dyn ViewHost>,
}

#[async_trait]
impl Plugin for UiInbox {
    fn manifest(&self) -> Manifest {
        Manifest::new("ui-inbox")
            .requires::<dyn AgentService>()
            .requires::<dyn UiShell>()
            .requires::<dyn ViewHost>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let agent = ctx.require::<dyn AgentService>()?;
        let shell = ctx.require::<dyn UiShell>()?;
        let views = ctx.require::<dyn ViewHost>()?;
        let data = model::start(&ctx, agent.clone(), shell.clone())?;
        let (route, page) = watch::channel(Page::Needs);
        let (summary, nav) = watch::channel(Default::default());
        let to = shell.clone();
        let choose = route.clone();
        let show = ctx.callback(move |_: Action| {
            choose.send_replace(Page::Needs);
            to.reveal("inbox");
            async { Ok(None) }
        });
        let command = Command {
            name: Some("inbox.show".into()),
            title: "Show Needs You".into(),
            shortcut: Some("secondary-i".into()),
            action: Action::new("inbox.show"),
        };
        shell.contribute(&ctx, DataContribution::Command(command), show)?;
        let to = shell.clone();
        let sidebar = ViewFactory::new(move |_, cx| Navigation::new(to, route, nav, cx));
        views.add_view(
            &ctx,
            Slot::SidebarLeft,
            ViewInfo::new("inbox.navigation", "Activity"),
            sidebar,
        )?;
        let services = Services {
            ctx: ctx.clone(),
            agent,
            shell,
            views: views.clone(),
        };
        let main = ViewFactory::new(move |window, cx| {
            Inbox::new(services, data, page, summary, window, cx)
        });
        views.add_view(
            &ctx,
            Slot::WorkspaceTabs,
            ViewInfo::new("inbox", "Needs You"),
            main,
        )?;
        ctx.effect(async move {
            views.set_badge("inbox", Badge::default());
        })?;
        Ok(())
    }
}
