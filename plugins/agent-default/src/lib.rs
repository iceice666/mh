//! Sessions, turns and approvals, and the agent loop.
//!
//! The specification is `plans/agent.md`.

mod compact;
mod follow;
mod roles;
mod rules;
mod service;
mod session;
mod turn;

use std::path::PathBuf;
use std::sync::Arc;

use contract_agent::{
    AgentDef, AgentId, AgentRegistry, AgentService, Approvals, ModelId, Questions, ToolFilter,
};
use contract_llm::Llm;
use contract_session::SessionStore;
use contract_tools::ToolRegistry;
use mh_core::{CancellationToken, Context, Manifest, Plugin, async_trait};
use mh_profile::{ConfigError, PluginConfig};
use serde::Deserialize;

use crate::service::{Handle, Service};

/// Without anything that changes from day to day, see [`AgentDef::system_prompt`].
const SYSTEM_PROMPT: &str = "\
You are a coding agent. You work on the files in the working directory of the user, with \
the tools that you have. Paths are relative to that directory.

Look at the files before you make a claim about them or change them. When a tool fails, \
read the error and find another way, or say what stopped you. When the task is done, say \
briefly what you did and what you did not check.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    /// `<provider>/<model>`, see [`AgentDefault::with_small_model`].
    small_model: Option<String>,
}

pub struct AgentDefault {
    default_cwd: Option<PathBuf>,
    config_dir: PathBuf,
    data_dir: PathBuf,
    small_model: tokio::sync::watch::Sender<Option<ModelId>>,
    activity: Arc<tokio::sync::RwLock<()>>,
}

impl AgentDefault {
    /// A running operation holds a read lease until it has ended.
    pub fn idle(&self) -> Option<tokio::sync::OwnedRwLockWriteGuard<()>> {
        self.activity.clone().try_write_owned().ok()
    }

    pub fn update_model(&self, next: &Self) {
        self.small_model
            .send_replace(next.small_model.borrow().clone());
    }

    /// `default_cwd` is for sessions that do not name a working directory. Without one,
    /// they have to. `config_dir` gets the roles in `agents/`, and `data_dir` the rules
    /// that the user keeps for a directory.
    pub fn new(
        default_cwd: impl Into<Option<PathBuf>>,
        config_dir: PathBuf,
        data_dir: PathBuf,
    ) -> Self {
        Self {
            default_cwd: default_cwd.into(),
            config_dir,
            data_dir,
            small_model: tokio::sync::watch::channel(None).0,
            activity: Arc::default(),
        }
    }

    /// The model for the work around a conversation that needs no strong model: the
    /// summary of a long history, and the title of a session. Without one, the model
    /// of the session does it.
    pub fn with_small_model(mut self, model: Option<ModelId>) -> Self {
        self.small_model = tokio::sync::watch::channel(model).0;
        self
    }

    /// Takes `[plugin.agent-default]` of the profile.
    pub fn with_settings(self, config: &PluginConfig<'_>) -> Result<Self, ConfigError> {
        let settings: Settings = config.parse()?;
        let small = match &settings.small_model {
            Some(model) => {
                let wrong = |_| config.error("`small_model` is not `<provider>/<model>`");
                Some(model.parse().map_err(wrong)?)
            }
            None => None,
        };
        Ok(self.with_small_model(small))
    }
}

#[async_trait]
impl Plugin for AgentDefault {
    fn manifest(&self) -> Manifest {
        Manifest::new("agent-default")
            .requires::<dyn Llm>()
            .requires::<dyn ToolRegistry>()
            .requires::<dyn SessionStore>()
            .provides::<dyn AgentService>()
            .provides::<dyn AgentRegistry>()
            .provides::<dyn Approvals>()
            .provides::<dyn Questions>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        // Effects run after the tasks have ended, so the subscriptions still get the
        // last events of the turns.
        let gone = CancellationToken::new();
        ctx.effect({
            let gone = gone.clone();
            async move { gone.cancel() }
        })?;
        let (cwd, config_dir, data_dir) = (
            self.default_cwd.clone(),
            self.config_dir.clone(),
            self.data_dir.clone(),
        );
        let small = self.small_model.subscribe();
        let service = Service::load(
            &ctx,
            cwd,
            config_dir,
            data_dir,
            small,
            self.activity.clone(),
            gone,
        )
        .await?;
        let service = Handle(service);
        service.repair().await;
        service.register(
            &ctx,
            AgentDef {
                id: AgentId::new("default"),
                description: "Works on the files of a project.".to_string(),
                system_prompt: SYSTEM_PROMPT.to_string(),
                model: None,
                tools: ToolFilter::All,
            },
        )?;
        let service = Arc::new(service);
        ctx.provide::<dyn AgentService>(service.clone())?;
        ctx.provide::<dyn AgentRegistry>(service.clone())?;
        ctx.provide::<dyn Approvals>(service.clone())?;
        ctx.provide::<dyn Questions>(service)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_settings_are_refused() {
        PluginConfig::assert_no_unknown_fields::<Settings>("small_model = \"a/b\"");
    }
}
