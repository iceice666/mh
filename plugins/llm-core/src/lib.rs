//! The providers, their models, and retries of model calls.
//!
//! The protocols are plugins of their own. They register in [`LlmProtocols`].

mod catalog;
mod price;
mod provider;
mod service;

use std::path::PathBuf;
use std::sync::Arc;

use contract_auth::{AuthKind, Credentials};
use contract_llm::{Llm, LlmProtocols};
use mh_core::{Context, Manifest, Plugin, async_trait};
use mh_profile::{ConfigError, PluginConfig};

pub use crate::provider::Settings;
use crate::provider::providers;
use crate::service::{Models, Service};

pub struct LlmCore {
    models: tokio::sync::watch::Sender<Arc<Models>>,
}

impl LlmCore {
    /// `config_dir` is the config directory of mh. A key can be in a file in it.
    pub fn new(config: &PluginConfig<'_>, config_dir: PathBuf) -> Result<Self, ConfigError> {
        let settings: Settings = config.parse()?;
        let providers = providers(&settings, &config_dir).map_err(|e| config.error(e))?;
        Ok(Self {
            models: tokio::sync::watch::channel(Arc::new(Models::new(
                providers,
                settings.default_model,
            )))
            .0,
        })
    }

    /// Existing requests retain the catalog and settings from their first attempt.
    pub fn update_models(&self, next: &Self) -> bool {
        if self.uses_siwc() != next.uses_siwc() {
            return false;
        }
        self.models.send_replace(next.models.borrow().clone());
        true
    }

    fn uses_siwc(&self) -> bool {
        self.models
            .borrow()
            .providers
            .iter()
            .any(|(p, _)| p.auth == AuthKind::Siwc)
    }
}

#[async_trait]
impl Plugin for LlmCore {
    fn manifest(&self) -> Manifest {
        let manifest = Manifest::new("llm-core")
            .provides::<dyn Llm>()
            .provides::<dyn LlmProtocols>();
        // A profile with only API keys does not need `auth-siwc`.
        if self.uses_siwc() {
            manifest.requires::<dyn Credentials>()
        } else {
            manifest
        }
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let credentials = match self.uses_siwc() {
            true => Some(ctx.require::<dyn Credentials>()?),
            false => None,
        };
        let service = Service::new(self.models.subscribe(), credentials)?;
        let service = Arc::new(service);
        ctx.provide::<dyn Llm>(service.clone())?;
        ctx.provide::<dyn LlmProtocols>(service)?;
        Ok(())
    }
}
