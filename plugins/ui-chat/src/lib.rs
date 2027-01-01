//! The conversation, the input and the approvals.

mod chat;
mod choice;
mod directory;
#[cfg(any(test, feature = "measure"))]
#[doc(hidden)]
pub mod frames;
mod machine;
mod permissions;
mod row;
mod send;
mod transcript;
mod tree;

use contract_agent::{AgentId, AgentService};
use contract_remote::ConnectionsWatch;
use contract_ui::{Action, Command, DataContribution, Slot, UiShell};
use contract_workspace::WorkspaceService;
use mh_core::{Context, Manifest, Plugin, async_trait};
use tokio::sync::mpsc;
use ui_native_api::{ViewFactory, ViewHost, ViewInfo};

use crate::chat::{Chat, Services};
use crate::choice::{Choices, Pending};
use crate::permissions::Permissions;

/// The agent of `js-host` for the plugins that the user makes with it.
const CREATIVE: &str = "creative";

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
        // The shell owns the model channel and outlives this plugin.
        let stop = ctx.cancel_token();
        let follow = choices.clone().follow();
        ctx.spawn(async move {
            stop.run_until_cancelled(follow).await;
        })?;

        // Only the client of a server gets an answer.
        let (answer, mut answers) = mpsc::unbounded_channel();
        ctx.emit(ConnectionsWatch { answer }).await;
        let pending = Pending::default();
        let services = Services {
            plugin: ctx.clone(),
            agent: agent.clone(),
            files,
            shell: shell.clone(),
            servers: answers.try_recv().ok(),
            pending: pending.clone(),
        };
        let chosen = choices.clone();
        let view = ViewFactory::new(move |window, cx| Chat::new(services, chosen, window, cx));
        let info = ViewInfo::new("chat", "Conversation");
        views.add_view(&ctx, Slot::WorkspaceTabs, info, view)?;

        // A long conversation costs more with each message. The user can make the
        // model go on from a summary. The agent does the same when it has to.
        let compact = DataContribution::Command(Command {
            name: Some("chat.compact".to_string()),
            title: "Summarise the conversation for the model".to_string(),
            shortcut: None,
            action: Action::new("chat.compact"),
        });
        let for_summary = agent.clone();
        let on_compact = ctx.callback(move |action: Action| {
            let agent = for_summary.clone();
            async move {
                let Some(session) = action.session else {
                    return Err("There is no conversation to summarise yet.".to_string());
                };
                let done = agent.compact(session).await;
                done.map(|()| None).map_err(|error| error.to_string())
            }
        });
        shell.contribute(&ctx, compact, on_compact)?;

        // The `creative` agent is another agent, not another mode. A command starts a
        // new session with it; every other new session uses the default agent.
        let creative = DataContribution::Command(Command {
            name: Some("chat.creative".to_string()),
            title: "New session with the creative agent".to_string(),
            shortcut: None,
            action: Action::new("chat.creative"),
        });
        let (for_agent, for_shell) = (agent.clone(), shell.clone());
        let chosen = pending.clone();
        let on_creative = ctx.callback(move |_: Action| {
            let (agent, shell, pending) = (for_agent.clone(), for_shell.clone(), chosen.clone());
            async move {
                let agents = agent.list_agents().await.map_err(|e| e.to_string())?;
                if !agents.iter().any(|agent| agent.id.as_str() == CREATIVE) {
                    let why = format!(
                        "There is no `{CREATIVE}` agent here: the profile needs `js-host`."
                    );
                    return Err(why);
                }
                pending.set(Some(AgentId::new(CREATIVE)));
                shell.show_session(None);
                shell.reveal("chat");
                Ok(None)
            }
        });
        shell.contribute(&ctx, creative, on_creative)?;

        let plugin = ctx.clone();
        let page =
            ViewFactory::new(move |_, cx| Permissions::new(plugin, agent, shell, choices, cx));
        let info = ViewInfo::new("settings.permissions", "Permissions").in_group("The agent");
        views.add_view(&ctx, Slot::Settings, info, page)?;
        Ok(())
    }
}
