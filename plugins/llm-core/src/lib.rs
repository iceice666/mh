//! The providers, their models, and retries of model calls.
//!
//! The protocols are plugins of their own. They register in [`LlmProtocols`].

mod catalog;
mod provider;
mod service;

use std::path::PathBuf;
use std::sync::Arc;

use contract_llm::{Llm, LlmProtocols};
use mh_core::{Context, Manifest, Plugin, async_trait};
use mh_profile::{ConfigError, PluginConfig};

pub use crate::provider::Settings;
use crate::provider::{Provider, providers};
use crate::service::Service;

pub struct LlmCore {
    settings: Settings,
    providers: Vec<Provider>,
}

impl LlmCore {
    /// `config_dir` is the config directory of mh. A key can be in a file in it.
    pub fn new(config: &PluginConfig<'_>, config_dir: PathBuf) -> Result<Self, ConfigError> {
        let settings: Settings = config.parse()?;
        let providers = providers(&settings, &config_dir).map_err(|e| config.error(e))?;
        Ok(Self {
            settings,
            providers,
        })
    }
}

#[async_trait]
impl Plugin for LlmCore {
    fn manifest(&self) -> Manifest {
        Manifest::new("llm-core")
            .provides::<dyn Llm>()
            .provides::<dyn LlmProtocols>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let default_model = self.settings.default_model.clone();
        let service = Arc::new(Service::new(self.providers.clone(), default_model)?);
        ctx.provide::<dyn Llm>(service.clone())?;
        ctx.provide::<dyn LlmProtocols>(service)?;
        Ok(())
    }
}
