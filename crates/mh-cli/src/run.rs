use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context as _, anyhow, bail, ensure};
use auth_siwc::AuthSiwc;
use cli_auth::CliAuth;
use cli_run::{CliRun, Request};
use mh_core::{Plugin, PluginState, Runtime};
use mh_profile::{ConfigError, Paths, Profile, Profiles};
use siwc::Siwc;
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::daemon;
#[cfg(feature = "gui")]
use crate::plugins::Window;
use crate::plugins::{BUILT_IN_PROFILES, Host, Table, build};
use crate::reload::Reload;

/// What the shell expects of a program that a signal ended: 128 and the number.
const INTERRUPTED: u8 = 130;
const TERMINATED: u8 = 143;

/// The plugin of a profile whose agent is in another process.
const REMOTE: &str = "rpc-client";

/// What to start.
pub struct Launch {
    pub table: Table,
    pub paths: Paths,
    pub profile: String,
    /// The directory in which mh was started is not the one for new sessions.
    pub no_directory: bool,
    /// `mh run` does one prompt and ends, so it offers no background commands.
    pub short_lived: bool,
    #[cfg(feature = "gui")]
    pub window: Option<Window>,
}

pub type Launched = (Runtime, Vec<Arc<dyn Plugin>>);

pub fn all(errors: Vec<ConfigError>) -> anyhow::Error {
    let lines: Vec<String> = errors.iter().map(ToString::to_string).collect();
    anyhow!("{}", lines.join("\n"))
}

impl Launch {
    pub fn new(paths: Paths, profile: String) -> Self {
        Self {
            table: Table::built_in(),
            paths,
            profile,
            no_directory: false,
            short_lived: false,
            #[cfg(feature = "gui")]
            window: None,
        }
    }

    pub fn read(&self) -> anyhow::Result<Profile> {
        let profiles = Profiles {
            builtin: BUILT_IN_PROFILES,
            dir: self.paths.config.clone(),
        };
        Ok(profiles.read(&self.profile)?)
    }

    /// The daemon and this process cannot have the same sessions.
    fn explain(&self, error: anyhow::Error) -> anyhow::Error {
        let text = format!("{error:#}");
        if !text.contains("already uses") {
            return error;
        }
        match daemon::pid(&self.paths) {
            Some(pid) if text.contains(&format!("the process {pid} already uses")) => {
                anyhow!("{text}\nThat is the daemon. Connect to it with `--profile remote`")
            }
            _ => error,
        }
    }

    /// Whether the profile has a window, so that the main thread has to run gpui.
    #[cfg(feature = "gui")]
    pub fn has_window(&self) -> anyhow::Result<bool> {
        let profile = self.read()?;
        let plugins = profile.plugins(&self.table.names()).map_err(all)?;
        Ok(plugins.iter().any(|plugin| plugin.name == "ui-shell"))
    }

    /// Also returns the runtime that has to get the plugins.
    pub fn plugins(&self, wanted: impl Fn(&str) -> bool) -> anyhow::Result<Launched> {
        let profile = self.read()?;
        let host = self.host()?;
        #[cfg(feature = "gui")]
        let host = if self.window.is_some() {
            crate::reload::with_editor(self, host, tokio::sync::watch::channel("Applied".into()).1)
        } else {
            host
        };
        let plugins = build(&self.table, &profile, &host, wanted).map_err(all)?;
        Ok((host.runtime, plugins))
    }

    pub(crate) fn host(&self) -> anyhow::Result<Host> {
        let cwd = std::env::current_dir().context("cannot find the working directory")?;
        let runtime = Runtime::new();
        let host = Host::new(self.paths.clone(), cwd, runtime);
        let host = host.short_lived(self.short_lived);
        let host = match self.no_directory {
            true => host.without_directory(),
            false => host,
        };
        #[cfg(feature = "gui")]
        let host = host.with_window(self.window.clone());
        Ok(host)
    }
}

/// Starts the plugins. It is an error when one of them does not run afterwards.
pub async fn launch(runtime: Runtime, plugins: Vec<Arc<dyn Plugin>>) -> anyhow::Result<Runtime> {
    for plugin in plugins {
        runtime.add(plugin)?;
    }
    runtime.start().await?;
    let mut problems = Vec::new();
    for plugin in runtime.status() {
        let name = plugin.name;
        match plugin.state {
            PluginState::Active => {}
            PluginState::Pending => {
                let services: Vec<_> = plugin.waiting_for.iter().map(ToString::to_string).collect();
                let services = services.join(", ");
                problems.push(format!("the plugin `{name}` waits for {services}"));
            }
            _ => {
                let error = plugin.error.unwrap_or_else(|| "it stopped".to_string());
                problems.push(format!("the plugin `{name}` failed: {error}"));
            }
        }
    }
    if problems.is_empty() {
        return Ok(runtime);
    }
    runtime.shutdown().await;
    bail!("{}", problems.join("\n"))
}

/// Stops the plugins, the agent first. The protocol and tool plugins provide no Service,
/// so nothing else makes them wait for it. Without them, a running turn would fail
/// instead of being cancelled.
pub async fn stop(runtime: &Runtime) {
    // An error means that this profile has no agent.
    let _ = runtime.disable("agent-default").await;
    runtime.shutdown().await;
}

/// Ctrl-C, and what a service manager sends.
struct Signals {
    interrupt: Signal,
    terminate: Signal,
}

impl Signals {
    fn new() -> std::io::Result<Self> {
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }

    /// The exit code for the signal that came.
    async fn recv(&mut self) -> u8 {
        tokio::select! {
            _ = self.interrupt.recv() => INTERRUPTED,
            _ = self.terminate.recv() => TERMINATED,
        }
    }
}

/// `mh --profile <name>`: runs until a signal comes or `closed` has a message, which means
/// that the user closed the window.
pub async fn serve(
    launch_: Launch,
    mut closed: Option<mpsc::UnboundedReceiver<()>>,
) -> anyhow::Result<u8> {
    let mut signals = Signals::new()?;
    let mut reload = Reload::prepare(&launch_)?;
    // A signal during the start drops the runtime, and the process ends.
    let runtime = tokio::select! {
        runtime = launch(reload.host.runtime.clone(), reload.plugins.clone()) => runtime.map_err(|e| launch_.explain(e))?,
        code = signals.recv() => return Ok(code),
    };
    let closed = async {
        match &mut closed {
            Some(closed) => closed.recv().await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        _ = signals.recv() => {}
        _ = closed => {}
        _ = reload.watch() => {}
    }
    stop(&runtime).await;
    Ok(0)
}

/// `mh run`: one prompt.
pub async fn run(mut launch_: Launch, mut request: Request) -> anyhow::Result<ExitCode> {
    launch_.short_lived = true;
    let ready = CancellationToken::new();
    let (done, result) = mpsc::unbounded_channel();
    let wanted = |name: &str| !name.starts_with("ui-") && name != "cli-run";
    let (runtime, mut plugins) = launch_.plugins(wanted)?;
    if plugins.iter().any(|p| p.manifest().name == REMOTE) {
        request.is_remote = true;
    } else {
        // A directory of this machine would mean nothing on a server.
        let here = std::env::current_dir().context("cannot find the working directory")?;
        request.cwd = Some(match request.cwd {
            Some(cwd) if cwd.starts_with("~") => cwd,
            Some(cwd) => here.join(cwd),
            None => here,
        });
    }
    plugins.push(Arc::new(CliRun::new(request, ready.clone(), done)));
    let ran = command(runtime, plugins, ready, result).await;
    ran.map_err(|e| launch_.explain(e))
}

/// `mh auth push`: signs in for the server of the profile.
pub async fn push(launch_: Launch) -> anyhow::Result<ExitCode> {
    let siwc = Siwc::new(launch_.paths.data.clone())?;
    let (done, result) = mpsc::unbounded_channel();
    let (runtime, mut plugins) = launch_.plugins(|name| name == REMOTE)?;
    let profile = &launch_.profile;
    ensure!(
        !plugins.is_empty(),
        "the profile `{profile}` has no plugin `{REMOTE}`, so it names no server"
    );
    let request = cli_auth::Request::Push;
    plugins.push(Arc::new(CliAuth::new(request, siwc, done)));
    command(runtime, plugins, CancellationToken::new(), result).await
}

/// The other `mh auth ...`. The profile has no part in it: `auth-siwc` has no settings.
pub async fn auth(paths: &Paths, request: cli_auth::Request) -> anyhow::Result<ExitCode> {
    let siwc = Siwc::new(paths.data.clone())?;
    let (done, result) = mpsc::unbounded_channel();
    let mut plugins: Vec<Arc<dyn Plugin>> = Vec::new();
    if request.needs_service() {
        plugins.push(Arc::new(AuthSiwc::new(paths.data.clone(), siwc.clone())));
    }
    plugins.push(Arc::new(CliAuth::new(request, siwc, done)));
    command(Runtime::new(), plugins, CancellationToken::new(), result).await
}

/// Runs the plugins until `result` says whether the command did its work, or until a
/// signal comes. `ready` is cancelled when all plugins run.
async fn command(
    runtime: Runtime,
    plugins: Vec<Arc<dyn Plugin>>,
    ready: CancellationToken,
    mut result: mpsc::UnboundedReceiver<bool>,
) -> anyhow::Result<ExitCode> {
    let mut signals = Signals::new()?;
    let runtime = tokio::select! {
        runtime = launch(runtime, plugins) => runtime?,
        code = signals.recv() => return Ok(code.into()),
    };
    ready.cancel();
    let code = tokio::select! {
        completed = result.recv() => match completed {
            Some(true) => ExitCode::SUCCESS,
            _ => ExitCode::FAILURE,
        },
        code = signals.recv() => code.into(),
    };
    stop(&runtime).await;
    Ok(code)
}
