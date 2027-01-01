use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use mh_core::{Plugin, Runtime};
use mh_profile::{ConfigError, NoSettings, Paths, PluginConfig, Profile};

const DESKTOP: &str = include_str!("../../../profiles/desktop.toml");
const REMOTE: &str = include_str!("../../../profiles/remote.toml");

/// The profiles in the program.
pub const BUILT_IN_PROFILES: &[(&str, &str)] = &[
    ("desktop", DESKTOP),
    ("server", include_str!("../../../profiles/server.toml")),
    ("remote", REMOTE),
    // Existing overrides can still extend the old names.
    ("native", DESKTOP),
    ("native-remote", REMOTE),
];

/// Where mh puts the worktrees that it makes: next to its data directory and not in
/// it, so that the file tools can work there.
pub fn worktrees(paths: &Paths) -> PathBuf {
    let beside = paths.data.parent().unwrap_or(&paths.data);
    beside.join("mh-worktrees")
}

/// What the constructors of the plugins can need.
#[derive(Clone)]
pub struct Host {
    pub paths: Paths,
    /// The working directory of sessions that do not name one.
    /// The working directory of sessions that name none.
    pub cwd: Option<PathBuf>,
    /// This process runs one prompt and ends, like `mh run`. Background commands are
    /// not offered.
    pub short_lived: bool,
    pub(crate) validating: bool,
    /// The runtime that will get the plugins.
    pub runtime: Runtime,
    pub(crate) keep: Arc<OnceLock<BTreeSet<String>>>,
    #[cfg(feature = "gui")]
    window: Option<Window>,
    #[cfg(feature = "gui")]
    pub(crate) editor: Option<ui_shell::ProfileEditor>,
}

/// What `ui-shell` needs from the program.
#[cfg(feature = "gui")]
#[derive(Clone)]
pub struct Window {
    pub ui: ui_native_api::UiThread,
    /// Gets a message when the user closes the window.
    pub closed: tokio::sync::mpsc::UnboundedSender<()>,
    /// Shows the notifications in place of the system. `None` is the system.
    pub notifier: Option<Arc<dyn ui_shell::Notifier>>,
}

impl Host {
    pub fn new(paths: Paths, cwd: PathBuf, runtime: Runtime) -> Self {
        Self {
            paths,
            cwd: Some(cwd),
            short_lived: false,
            validating: false,
            runtime,
            keep: Arc::default(),
            #[cfg(feature = "gui")]
            window: None,
            #[cfg(feature = "gui")]
            editor: None,
        }
    }

    /// Each session has to name its working directory.
    pub fn without_directory(mut self) -> Self {
        self.cwd = None;
        self
    }

    /// This process runs one prompt and ends: no background commands.
    pub fn short_lived(mut self, short_lived: bool) -> Self {
        self.short_lived = short_lived;
        self
    }

    #[cfg(feature = "gui")]
    pub fn with_window(mut self, window: Option<Window>) -> Self {
        self.window = window;
        self
    }
}

/// The plugins that bring the commands of `host-admin` to the user, with everything that
/// they need. Without one of them, nobody could start it again.
fn keep(plugins: &[Arc<dyn Plugin>]) -> BTreeSet<String> {
    let manifests: Vec<_> = plugins.iter().map(|plugin| plugin.manifest()).collect();
    let mut keep = BTreeSet::new();
    let mut open = vec!["host-admin", "ui-shell", "rpc-server"];
    while let Some(name) = open.pop() {
        let Some(manifest) = manifests.iter().find(|manifest| manifest.name == name) else {
            continue;
        };
        if keep.insert(name.to_string()) {
            let needs = |other: &&mh_core::Manifest| {
                let mut requires = manifest.requires.iter();
                requires.any(|key| other.provides.contains(key))
            };
            open.extend(manifests.iter().filter(needs).map(|m| m.name));
        }
    }
    keep
}

type Make =
    Arc<dyn Fn(&Host, &PluginConfig<'_>) -> Result<Arc<dyn Plugin>, ConfigError> + Send + Sync>;

/// All plugins that a profile can name.
#[derive(Clone)]
pub struct Table(Vec<(&'static str, Make)>);

impl Table {
    pub fn empty() -> Self {
        Self(Vec::new())
    }

    /// The plugins in this program.
    pub fn built_in() -> Self {
        let mut table = Self::empty();
        table.add_with("agent-default", |host, config| {
            let agent = agent_default::AgentDefault::new(
                host.cwd.clone(),
                host.paths.config.clone(),
                host.paths.data.clone(),
            );
            agent.with_settings(config)
        });
        table.add("agent-instructions", |host| {
            agent_instructions::AgentInstructions::new(host.paths.config.clone())
        });
        table.add("approval-default", |_| approval_default::ApprovalDefault);
        table.add_with("auth-siwc", |host, config| {
            config.parse::<NoSettings>()?;
            let siwc = siwc::Siwc::new(host.paths.data.clone());
            let siwc = siwc.map_err(|e| config.error(e.to_string()))?;
            Ok(auth_siwc::AuthSiwc::new(host.paths.data.clone(), siwc))
        });
        table.add("contrib-core", |_| contrib_core::ContribCore);
        table.add("host-admin", |host| {
            host_admin::HostAdmin::new(host.runtime.clone(), host.keep.clone())
        });
        table.add_with("js-host", |host, config| {
            js_host::JsHost::new(config, host.paths.config.clone())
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
        table.add("ptc-quickjs", |_| ptc_quickjs::PtcQuickjs::default());
        table.add_with("remote-web", |host, config| {
            if host.short_lived {
                return Err(config.error("remote-web requires a persistent server"));
            }
            if !host.validating {
                config.require_local_file(&host.paths.config)?;
            }
            remote_web::RemoteWeb::new(config, &host.paths.data)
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
        table.add("terminal-pty", |_| terminal_pty::TerminalPty::default());
        table.add("tool-ask", |_| tool_ask::ToolAsk);
        table.add("tool-fs", |host| {
            let own = host.paths.all().map(|dir| dir.to_path_buf());
            tool_fs::ToolFs::new(own.into())
        });
        table.add_with("tool-mcp", |host, config| {
            if host.validating {
                tool_mcp::ToolMcp::draft(config)
            } else {
                tool_mcp::ToolMcp::new(config, &host.paths.config)
            }
        });
        table.add("tool-plan", |_| tool_plan::ToolPlan);
        table.add_with("tool-shell", |host, config| {
            let shell =
                tool_shell::ToolShell::new(host.paths.data.clone()).with_settings(config)?;
            Ok(match host.short_lived {
                true => shell.with_background(false),
                false => shell,
            })
        });
        table.add("tool-task", |_| tool_task::ToolTask);
        table.add("tool-web", |host| {
            tool_web::ToolWeb::new(host.paths.config.clone())
        });
        table.add("tools-core", |host| {
            tools_core::ToolsCore::new(host.paths.data.clone())
        });
        table.add("workspace-direnv", |_| workspace_direnv::WorkspaceDirenv);
        table.add("workspace-git", |host| {
            let own = host.paths.all().map(|dir| dir.to_path_buf());
            workspace_git::WorkspaceGit::new(
                host.paths.data.clone(),
                worktrees(&host.paths),
                own.into(),
            )
        });
        table.add_window();
        table
    }

    #[cfg(feature = "gui")]
    fn add_window(&mut self) {
        self.add_with("ui-auth", |host, config| {
            config.parse::<NoSettings>()?;
            let siwc = siwc::Siwc::new(host.paths.data.clone());
            Ok(ui_auth::UiAuth::new(
                siwc.map_err(|e| config.error(e.to_string()))?,
            ))
        });
        self.add("ui-chat", |_| ui_chat::UiChat);
        self.add("ui-files", |_| ui_files::UiFiles);
        self.add("ui-inbox", |_| ui_inbox::UiInbox);
        self.add("ui-review", |_| ui_review::UiReview);
        self.add("ui-sessions", |_| ui_sessions::UiSessions);
        self.add_with("ui-shell", |host, config| {
            let settings = config.parse::<ui_shell::Settings>()?;
            let window = host.window.clone();
            let window = window.ok_or_else(|| config.error("there is no window here"))?;
            let (config, state) = (&host.paths.config, &host.paths.state);
            let shell = ui_shell::UiShellPlugin::new(window.ui, window.closed, config, state)
                .with_settings(settings);
            let shell = match &host.editor {
                Some(editor) => shell.with_profile(editor.clone()),
                None => shell,
            };
            Ok(match window.notifier {
                Some(notifier) => shell.with_notifier(notifier),
                None => shell,
            })
        });
        self.add("ui-status", |_| ui_status::UiStatus);
        self.add("ui-tasks", |_| ui_tasks::UiTasks);
        self.add("ui-terminal", |_| ui_terminal::UiTerminal);
    }

    /// `mh run` can still use a profile that names these.
    #[cfg(not(feature = "gui"))]
    fn add_window(&mut self) {
        let names = [
            "ui-auth",
            "ui-chat",
            "ui-files",
            "ui-inbox",
            "ui-review",
            "ui-sessions",
            "ui-shell",
            "ui-status",
            "ui-tasks",
            "ui-terminal",
        ];
        for name in names {
            let make: Make = Arc::new(|_, config| {
                Err(config.error("this mh was built without the window (feature `gui`)"))
            });
            self.0.push((name, make));
        }
    }

    pub fn names(&self) -> Vec<&'static str> {
        self.0.iter().map(|(name, _)| *name).collect()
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
        let make: Make = Arc::new(move |host, config| Ok(Arc::new(make(host, config)?)));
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
    let known = table.names();
    let mut plugins = Vec::new();
    let mut errors = Vec::new();
    let enabled_plugins = profile.plugins(&known)?;
    let proxy = enabled_plugins
        .iter()
        .any(|plugin| plugin.name == "rpc-client");
    for enabled in enabled_plugins {
        if !wanted(&enabled.name) {
            continue;
        }
        // The mobile root checks apply to this machine's filesystem only.
        if proxy && enabled.name == "remote-web" {
            errors.push(
                enabled
                    .config
                    .error("enable remote-web on the server, not the RPC client"),
            );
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
        let _ = host.keep.set(keep(&plugins));
        Ok(plugins)
    } else {
        Err(errors)
    }
}
