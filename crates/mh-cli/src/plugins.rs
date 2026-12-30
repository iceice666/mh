use std::path::PathBuf;
use std::sync::Arc;

use mh_core::Plugin;
use mh_profile::{ConfigError, NoSettings, Paths, PluginConfig, Profile};

/// The profiles in the program.
pub const BUILT_IN_PROFILES: &[(&str, &str)] = &[
    ("desktop", include_str!("../../../profiles/desktop.toml")),
    ("server", include_str!("../../../profiles/server.toml")),
    ("remote", include_str!("../../../profiles/remote.toml")),
];

/// What the constructors of the plugins can need.
pub struct Host {
    pub paths: Paths,
    /// The working directory of sessions that do not name one.
    pub cwd: PathBuf,
}

type Make =
    Box<dyn Fn(&Host, &PluginConfig<'_>) -> Result<Arc<dyn Plugin>, ConfigError> + Send + Sync>;

/// All plugins that a profile can name.
pub struct Table(Vec<(&'static str, Make)>);

impl Table {
    pub fn empty() -> Self {
        Self(Vec::new())
    }

    /// The plugins in this program.
    pub fn built_in() -> Self {
        let mut table = Self::empty();
        table.add("agent-default", |host| {
            agent_default::AgentDefault::new(host.cwd.clone())
        });
        table.add("approval-default", |_| approval_default::ApprovalDefault);
        table.add_with("auth-siwc", |host, config| {
            config.parse::<NoSettings>()?;
            let siwc = siwc::Siwc::new(host.paths.data.clone());
            let siwc = siwc.map_err(|e| config.error(e.to_string()))?;
            Ok(auth_siwc::AuthSiwc::new(host.paths.data.clone(), siwc))
        });
        table.add("llm-anthropic-messages", |_| {
            llm_anthropic_messages::LlmAnthropicMessages
        });
        table.add_with("llm-core", |host, config| {
            llm_core::LlmCore::new(config, host.paths.config.clone())
        });
        table.add("llm-openai-chat", |_| llm_openai_chat::LlmOpenaiChat);
        table.add("llm-openai-responses", |_| {
            llm_openai_responses::LlmOpenaiResponses
        });
        table.add_with("rpc-client", |host, config| {
            rpc_client::RpcClient::new(config, &host.paths.config)
        });
        table.add_with("rpc-server", |host, config| {
            rpc_server::RpcServer::new(config, &host.paths.config)
        });
        table.add("session-sqlite", |host| {
            session_sqlite::SessionSqlite::new(host.paths.data.clone())
        });
        table.add("tool-fs", |host| {
            let own = host.paths.all().map(|dir| dir.to_path_buf());
            tool_fs::ToolFs::new(own.into())
        });
        table.add("tool-shell", |_| tool_shell::ToolShell);
        table.add("tools-core", |host| {
            tools_core::ToolsCore::new(host.paths.data.clone())
        });
        table
    }

    /// Adds a plugin without settings.
    pub fn add<P: Plugin + 'static>(
        &mut self,
        name: &'static str,
        make: impl Fn(&Host) -> P + Send + Sync + 'static,
    ) {
        self.add_with(name, move |host, config| {
            config.parse::<NoSettings>()?;
            Ok(make(host))
        });
    }

    /// Adds a plugin that reads its own settings.
    pub fn add_with<P: Plugin + 'static>(
        &mut self,
        name: &'static str,
        make: impl Fn(&Host, &PluginConfig<'_>) -> Result<P, ConfigError> + Send + Sync + 'static,
    ) {
        let make: Make = Box::new(move |host, config| Ok(Arc::new(make(host, config)?)));
        self.0.push((name, make));
    }
}

/// Makes the plugins of a profile for which `wanted` is true. All mistakes in the
/// settings are reported at once.
pub fn build(
    table: &Table,
    profile: &Profile,
    host: &Host,
    wanted: impl Fn(&str) -> bool,
) -> Result<Vec<Arc<dyn Plugin>>, Vec<ConfigError>> {
    let known: Vec<&str> = table.0.iter().map(|(name, _)| *name).collect();
    let mut plugins = Vec::new();
    let mut errors = Vec::new();
    for enabled in profile.plugins(&known)? {
        if !wanted(&enabled.name) {
            continue;
        }
        let entry = table.0.iter().find(|(name, _)| *name == enabled.name);
        let (_, make) = entry.expect("`plugins` refuses unknown names");
        match make(host, &enabled.config) {
            Ok(plugin) => plugins.push(plugin),
            Err(error) => errors.push(error),
        }
    }
    if errors.is_empty() {
        Ok(plugins)
    } else {
        Err(errors)
    }
}
