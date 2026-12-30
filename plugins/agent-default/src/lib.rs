//! Sessions, turns and approvals, and the agent loop.
//!
//! The specification is `plans/agent.md`.

mod follow;
mod rules;
mod service;
mod session;
mod turn;

use std::path::PathBuf;
use std::sync::Arc;

use contract_agent::{AgentDef, AgentId, AgentRegistry, AgentService, Approvals, ToolFilter};
use contract_llm::Llm;
use contract_session::SessionStore;
use contract_tools::ToolRegistry;
use mh_core::{CancellationToken, Context, Manifest, Plugin, async_trait};

use crate::service::{Handle, Service};

/// Without anything that changes from day to day, see [`AgentDef::system_prompt`].
const SYSTEM_PROMPT: &str = "\
You are a coding agent. You work on the files in the working directory of the user, with \
the tools that you have. Paths are relative to that directory.

Look at the files before you make a claim about them or change them. When a tool fails, \
read the error and find another way, or say what stopped you. When the task is done, say \
briefly what you did and what you did not check.";

pub struct AgentDefault {
    default_cwd: Option<PathBuf>,
    data_dir: PathBuf,
}

impl AgentDefault {
    /// `default_cwd` is for sessions that do not name a working directory. Without one,
    /// they have to. `data_dir` gets the rules that the user keeps for a directory.
    pub fn new(default_cwd: impl Into<Option<PathBuf>>, data_dir: PathBuf) -> Self {
        Self {
            default_cwd: default_cwd.into(),
            data_dir,
        }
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
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        // Effects run after the tasks have ended, so the subscriptions still get the
        // last events of the turns.
        let gone = CancellationToken::new();
        ctx.effect({
            let gone = gone.clone();
            async move { gone.cancel() }
        })?;
        let (cwd, data_dir) = (self.default_cwd.clone(), self.data_dir.clone());
        let service = Service::load(&ctx, cwd, data_dir, gone).await?;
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
        ctx.provide::<dyn Approvals>(service)?;
        Ok(())
    }
}
