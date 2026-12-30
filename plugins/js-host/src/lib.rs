//! Loads plugins that are written in JavaScript or TypeScript.
//!
//! The specification is `plans/plugins.md`. Every plugin has its own thread and its own
//! engine (`crates/js-engine`), and a child scope that owns what it registered.

mod bridge;
mod fetch;
mod plugin;
mod slot;
mod source;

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
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            memory_limit_mb: 64,
            cpu_timeout_ms: 1000,
            await_timeout_ms: 30_000,
        }
    }
}

/// The smallest memory in which a plugin can start.
const LEAST_MEMORY_MB: usize = 4;

pub struct JsHost {
    dir: PathBuf,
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
        Ok(Self {
            dir: config_dir.join("plugins"),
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
            http: fetch::client().context("cannot make the HTTP client")?,
            limits: self.limits,
            await_limit: self.await_limit,
            ctx,
        };
        slot::start(Arc::new(shared), self.dir.clone()).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_settings_are_refused() {
        PluginConfig::assert_no_unknown_fields::<Settings>(
            "memory_limit_mb = 64\ncpu_timeout_ms = 1000\nawait_timeout_ms = 30000",
        );
    }
}
