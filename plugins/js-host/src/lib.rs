//! Loads plugins that are written in JavaScript or TypeScript.
//!
//! The specification is `plans/plugins.md`. Every plugin has its own thread and its own
//! engine (`crates/js-engine`), and a child scope that owns what it registered.

mod bridge;
mod creative;
mod fetch;
mod permissions;
mod plugin;
mod secret;
mod slot;
mod source;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use contract_agent::AgentRegistry;
use contract_tools::ToolRegistry;
use contract_ui::UiRegistry;
use js_engine::Limits;
use mh_core::{Context, Manifest, Plugin, async_trait};
use mh_profile::{ConfigError, PluginConfig};
use serde::Deserialize;

use permissions::{Permissions, Policy};
use secret::Binding;

/// The version of the interface for plugins, `js/types`.
pub const API: u64 = 1;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Settings {
    memory_limit_mb: usize,
    /// For JavaScript that runs without a pause.
    cpu_timeout_ms: u64,
    /// For a promise.
    await_timeout_ms: u64,
    grants: BTreeMap<String, Permissions>,
    drafts: BTreeSet<String>,
    secrets: BTreeMap<String, Binding>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            memory_limit_mb: 64,
            cpu_timeout_ms: 1000,
            await_timeout_ms: 30_000,
            grants: BTreeMap::new(),
            drafts: BTreeSet::new(),
            secrets: BTreeMap::new(),
        }
    }
}

/// The smallest memory in which a plugin can start.
const LEAST_MEMORY_MB: usize = 4;

pub struct JsHost {
    policy: Arc<Policy>,
    limits: Limits,
    await_limit: Duration,
}

impl JsHost {
    /// The plugins are in the directory `plugins` of `config_dir`.
    pub fn new(config: &PluginConfig<'_>, config_dir: PathBuf) -> Result<Self, ConfigError> {
        let settings: Settings = config.parse()?;
        if settings.memory_limit_mb < LEAST_MEMORY_MB {
            let error = format!("`memory_limit_mb` must be at least {LEAST_MEMORY_MB}");
            return Err(config.error(error));
        }
        if settings.cpu_timeout_ms == 0 || settings.await_timeout_ms == 0 {
            return Err(config.error("a timeout must be more than 0"));
        }
        let policy = Policy {
            config_dir,
            grants: settings.grants,
            drafts: settings.drafts,
            secrets: settings.secrets,
        };
        policy.validate().map_err(|e| config.error(e))?;
        Ok(Self {
            policy: Arc::new(policy),
            limits: Limits {
                memory: settings.memory_limit_mb.saturating_mul(1 << 20),
                cpu: Duration::from_millis(settings.cpu_timeout_ms),
                ..Limits::default()
            },
            await_limit: Duration::from_millis(settings.await_timeout_ms),
        })
    }
}

/// What all plugins share.
struct Shared {
    /// The scope of `js-host`.
    ctx: Context,
    tools: Arc<dyn ToolRegistry>,
    agents: Arc<dyn AgentRegistry>,
    ui: Arc<dyn UiRegistry>,
    http: reqwest::Client,
    policy: Arc<Policy>,
    limits: Limits,
    await_limit: Duration,
}

#[async_trait]
impl Plugin for JsHost {
    fn manifest(&self) -> Manifest {
        Manifest::new("js-host")
            .requires::<dyn ToolRegistry>()
            .requires::<dyn AgentRegistry>()
            .requires::<dyn UiRegistry>()
    }

    /// Returns when every plugin was loaded, or could not be loaded.
    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let shared = Shared {
            tools: ctx.require()?,
            agents: ctx.require()?,
            ui: ctx.require()?,
            policy: self.policy.clone(),
            http: fetch::client().context("cannot make the HTTP client")?,
            limits: self.limits,
            await_limit: self.await_limit,
            ctx,
        };
        slot::start(Arc::new(shared), self.policy.config_dir.join("plugins")).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_settings_are_refused() {
        PluginConfig::assert_no_unknown_fields::<Settings>(
            r#"memory_limit_mb = 64
cpu_timeout_ms = 1000
await_timeout_ms = 30000
drafts = ['demo']
[grants.demo]
secrets = ['example']
[secrets.example]
env = 'DUMMY'
url = 'https://example.invalid/usage'"#,
        );
    }
}
