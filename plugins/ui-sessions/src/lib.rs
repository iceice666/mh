//! The list of the sessions, the title of the one on the screen, and the page of the
//! archived ones. They stay up to date by themselves.

mod list;
mod views;

use contract_agent::AgentService;
use contract_remote::ConnectionsWatch;
use contract_ui::{Action, Command, DataContribution, Slot, UiShell};
use mh_core::{Manifest, Plugin, async_trait};
use tokio::sync::mpsc;
use ui_native_api::{ViewFactory, ViewHost, ViewInfo, follow};

use crate::views::{Archived, Calls, Sessions, Title};

/// The name of the list, for `reveal`.
const LIST: &str = "sessions";
/// The settings page with the archived sessions.
const ARCHIVED: &str = "settings.archived";
/// The settings page with the servers, which `ui-status` has.
const SERVERS: &str = "settings.connections";

/// The names of the commands, and the shortcuts that they come with.
const NEW: (&str, &str) = ("sessions.new", "secondary-n");
const SEARCH: (&str, &str) = ("sessions.search", "secondary-k");
/// The command of `ui-shell` for the settings, and their first page.
const SETTINGS: (&str, &str, &str) = ("shell.settings", "secondary-,", "settings.general");

pub struct UiSessions;

#[async_trait]
impl Plugin for UiSessions {
    fn manifest(&self) -> Manifest {
        Manifest::new("ui-sessions")
            .requires::<dyn AgentService>()
            .requires::<dyn UiShell>()
            .requires::<dyn ViewHost>()
    }

    async fn apply(&self, ctx: mh_core::Context) -> anyhow::Result<()> {
        let agent = ctx.require::<dyn AgentService>()?;
        let shell = ctx.require::<dyn UiShell>()?;
        let views = ctx.require::<dyn ViewHost>()?;
        // Each view follows the list on its own: they come and go on their own.
        let watch = || {
            let agent = agent.clone();
            follow(&ctx, move || {
                let agent = agent.clone();
                async move { agent.watch_sessions().await }
            })
        };

        // Only a client of a server gets an answer: `rpc-client` starts before this
        // plugin, which requires its Service. Without one there is nothing to switch.
        let (answer, mut answers) = mpsc::unbounded_channel();
        ctx.emit(ConnectionsWatch { answer }).await;
        let servers = answers.try_recv().ok();

        let (search, searches) = mpsc::unbounded_channel();
        let items = watch();
        let calls = Calls {
            plugin: ctx.clone(),
            agent: agent.clone(),
            shell: shell.clone(),
        };
        let workspace = views.workspace();
        let list = ViewFactory::new(move |window, cx| {
            Sessions::new(calls, servers, items, searches, workspace, window, cx)
        });
        views.add_view(
            &ctx,
            Slot::SidebarLeft,
            ViewInfo::new(LIST, "Sessions"),
            list,
        )?;

        let items = watch();
        let (plugin, for_view, to) = (ctx.clone(), agent.clone(), shell.clone());
        let title = ViewFactory::new(move |_, cx| Title::new(plugin, for_view, to, items, cx));
        let info = ViewInfo::new("sessions.title", "Title");
        views.add_view(&ctx, Slot::Titlebar, info, title)?;

        let items = watch();
        let (plugin, for_view, to) = (ctx.clone(), agent, shell.clone());
        let archived =
            ViewFactory::new(move |_, cx| Archived::new(plugin, for_view, to, items, cx));
        let info = ViewInfo::new(ARCHIVED, "Archived sessions").in_group("The agent");
        views.add_view(&ctx, Slot::Settings, info, archived)?;

        let command = |name: &str, title: &str, keys: &str| {
            DataContribution::Command(Command {
                name: Some(name.to_string()),
                title: title.to_string(),
                shortcut: Some(keys.to_string()),
                action: Action::new(name),
            })
        };
        let to = shell.clone();
        let new = ctx.callback(move |_: Action| {
            to.show_session(None);
            async { Ok(None) }
        });
        shell.contribute(&ctx, command(NEW.0, "New session", NEW.1), new)?;
        let to = shell.clone();
        let find = ctx.callback(move |_: Action| {
            // The list can be closed.
            to.reveal(LIST);
            let _ = search.send(());
            async { Ok(None) }
        });
        let search = command(SEARCH.0, "Search the sessions", SEARCH.1);
        shell.contribute(&ctx, search, find)?;
        Ok(())
    }
}
