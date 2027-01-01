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

use contract_agent::AgentService;
use contract_remote::ConnectionsWatch;
use contract_ui::{Action, Command, DataContribution, Slot, UiShell};
use contract_workspace::WorkspaceService;
use mh_core::{Context, Manifest, Plugin, async_trait};
use tokio::sync::mpsc;
use ui_native_api::{ViewFactory, ViewHost, ViewInfo};

use crate::chat::{Chat, Services};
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
        // The shell owns the model channel and outlives this plugin.
        let stop = ctx.cancel_token();
        let follow = choices.clone().follow();
        ctx.spawn(async move {
            stop.run_until_cancelled(follow).await;
        })?;

        // Only the client of a server gets an answer.
        let (answer, mut answers) = mpsc::unbounded_channel();
        ctx.emit(ConnectionsWatch { answer }).await;
        let services = Services {
            plugin: ctx.clone(),
            agent: agent.clone(),
            files,
            shell: shell.clone(),
            servers: answers.try_recv().ok(),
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

        let plugin = ctx.clone();
        let page =
            ViewFactory::new(move |_, cx| Permissions::new(plugin, agent, shell, choices, cx));
        let info = ViewInfo::new("settings.permissions", "Permissions").in_group("The agent");
        views.add_view(&ctx, Slot::Settings, info, page)?;
        Ok(())
    }
}
