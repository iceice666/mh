//! The command that signs in with ChatGPT, for the machine with the agent, and the
//! settings page for the models and the accounts.
//!
//! The browser is always on this machine. In the profile `remote`, `AuthService` is the
//! one of the server, so the credentials go there and are never in a file here.

mod page;
mod roles;

use std::sync::Arc;

use contract_agent::AgentService;
use contract_auth::AuthService;
use contract_ui::{Action, ActionResult, Command, DataContribution, Slot, UiShell};
use mh_core::{Context, Manifest, Plugin, async_trait};
use siwc::Siwc;
use tokio::sync::Mutex;
use ui_native_api::{ViewFactory, ViewHost, ViewInfo};

use crate::page::Accounts;
use crate::roles::RolesPage;

pub struct UiAuth {
    siwc: Siwc,
}

impl UiAuth {
    pub fn new(siwc: Siwc) -> Self {
        Self { siwc }
    }
}

pub(crate) struct SignIn {
    siwc: Siwc,
    auth: Arc<dyn AuthService>,
    shell: Arc<dyn UiShell>,
    /// Held during a sign-in.
    running: Mutex<()>,
}

#[async_trait]
impl Plugin for UiAuth {
    fn manifest(&self) -> Manifest {
        Manifest::new("ui-auth")
            .requires::<dyn AgentService>()
            .requires::<dyn AuthService>()
            .requires::<dyn UiShell>()
            .requires::<dyn ViewHost>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let shell = ctx.require::<dyn UiShell>()?;
        let sign_in = Arc::new(SignIn {
            siwc: self.siwc.clone(),
            auth: ctx.require::<dyn AuthService>()?,
            shell: shell.clone(),
            running: Mutex::new(()),
        });
        let agent = ctx.require::<dyn AgentService>()?;
        let (plugin, auth, to, with) = (
            ctx.clone(),
            sign_in.auth.clone(),
            shell.clone(),
            sign_in.clone(),
        );
        let page = ViewFactory::new(move |_, cx| Accounts::new(plugin, agent, auth, to, with, cx));
        let info = ViewInfo::new("settings.accounts", "Models and accounts").in_group("The agent");
        let views = ctx.require::<dyn ViewHost>()?;
        views.add_view(&ctx, Slot::Settings, info, page)?;

        // The roles that the user wrote in `agents/` of the config directory. A role
        // of a project is a file in the repository, and stays a file.
        let (plugin, agent, to) = (
            ctx.clone(),
            ctx.require::<dyn AgentService>()?,
            shell.clone(),
        );
        let page = ViewFactory::new(move |_, cx| RolesPage::new(plugin, agent, to, cx));
        let info = ViewInfo::new("settings.roles", "Roles").in_group("The agent");
        views.add_view(&ctx, Slot::Settings, info, page)?;
        let on_action = ctx.callback(move |_: Action| {
            let sign_in = sign_in.clone();
            async move { sign_in.run().await }
        });
        let command = Command {
            name: Some("auth.sign_in".into()),
            title: "Sign in with ChatGPT".into(),
            shortcut: None,
            action: Action::new("sign-in"),
        };
        shell.contribute(&ctx, DataContribution::Command(command), on_action)?;
        Ok(())
    }
}

impl SignIn {
    pub(crate) async fn run(&self) -> ActionResult {
        let Ok(_running) = self.running.try_lock() else {
            return Err("a sign-in is already waiting for the browser".into());
        };
        let say = |text: &str| self.shell.notify(text.to_string());
        let sign_in = async {
            // First, so that a problem with the server is known before the sign-in.
            let host = self.auth.host_id().await?;
            let record = self.siwc.sign_in_with_browser(host, say).await?;
            siwc::deliver(&*self.auth, record, say).await
        };
        let account = sign_in.await.map_err(|error| error.to_string())?;
        let email = account.email.unwrap_or_else(|| "ChatGPT".to_string());
        Ok(Some(format!(
            "Signed in as {email}. To use the ChatGPT plan, the profile of the agent needs \
             `openai = \"siwc\"` in [plugin.llm-core.auth]."
        )))
    }
}
