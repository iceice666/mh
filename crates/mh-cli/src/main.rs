use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Context as _;
use clap::{Parser, Subcommand};
use contract_auth::{HostId, ProviderId};
use contract_session::SessionId;
use mh_cli::{DaemonRequest, Launch};
use mh_profile::Paths;

/// How long the program waits at the end for work that blocks, like a file tool.
const LAST_WAIT: Duration = Duration::from_secs(1);

/// A coding agent made of plugins.
#[derive(Parser)]
#[command(name = "mh", version, args_conflicts_with_subcommands = true)]
struct Args {
    /// The profile: a file in the config directory, or one that is built in
    #[arg(long, default_value = "desktop")]
    profile: String,
    /// New sessions have to name their directory, instead of using this one
    #[arg(long)]
    no_directory: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Send one prompt, print what happens, and leave when the turn has ended
    Run {
        #[arg(long, default_value = "desktop")]
        profile: String,
        /// Go on with this session instead of a new one
        #[arg(long)]
        session: Option<String>,
        /// The working directory of the new session. For a server it is a path over
        /// there, like '~/code' in quotes. The default is this directory, or the one of
        /// the server. A daemon has none
        #[arg(long, value_name = "DIR", conflicts_with = "session")]
        cwd: Option<PathBuf>,
        /// A picture for the model: a PNG, JPEG, GIF or WebP file. Can be given
        /// several times
        #[arg(long, value_name = "FILE")]
        image: Vec<PathBuf>,
        prompt: String,
    },
    /// Sign in with ChatGPT, for this machine or for another one
    #[command(subcommand)]
    Auth(Auth),
    /// Keep an agent running in the background, for `--profile remote`
    #[command(subcommand)]
    Daemon(Daemon),
    /// Manage browser access to remote control on this machine
    #[command(subcommand)]
    Remote(Remote),
}

#[derive(Subcommand)]
enum Remote {
    /// Issue a one-use code, replacing any unfinished pairing
    Pair,
    /// Authorize the device showing this challenge
    Confirm { challenge: String },
    /// List authorized devices and how long their access lasts
    Devices,
    /// Remove a device by its id from `mh remote devices`
    Revoke { id: String },
}

fn remote(paths: &Paths, command: Remote) -> anyhow::Result<ExitCode> {
    use remote_web::auth::{CHALLENGE_SECONDS, CODE_SECONDS, DEVICE_SECONDS, Devices};

    let devices = Devices::new(&paths.data)?;
    match command {
        Remote::Pair => {
            let code = devices.pair()?;
            println!("Pairing code: {code}");
            println!("Enter it once on your phone within {CODE_SECONDS} seconds.");
            println!("Only confirm the challenge shown on your own phone.");
            println!("Within {CHALLENGE_SECONDS} seconds of pairing, run:");
            println!("  mh remote confirm <challenge>");
        }
        Remote::Confirm { challenge } => {
            let id = devices.confirm(&challenge)?;
            println!(
                "Authorized device {id} for {} days. Retry on your phone.",
                DEVICE_SECONDS / 86400
            );
        }
        Remote::Devices => {
            let active = devices.list()?;
            if active.is_empty() {
                println!("No authorized devices.");
            }
            for (id, seconds) in active {
                let minutes = seconds.div_ceil(60);
                let hours = minutes / 60;
                println!(
                    "{id}  expires in {}d {}h {}m",
                    hours / 24,
                    hours % 24,
                    minutes % 60
                );
            }
        }
        Remote::Revoke { id } => {
            devices.revoke(&id)?;
            println!("Revoked device {id}.");
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[derive(Subcommand)]
enum Daemon {
    /// Start it now and whenever the machine starts
    Start {
        /// A profile with `rpc-server` and without a window
        #[arg(long, default_value = "server")]
        profile: String,
    },
    /// Stop it, and do not start it again
    Stop,
    /// Stop and start it, for a new version of mh or of the profile
    Restart,
    /// Say whether it runs
    Status,
}

#[derive(Subcommand)]
enum Auth {
    /// Sign in to a provider in the browser. Only `openai` has a sign-in
    Login { provider: String },
    /// Sign in for another machine, and write the credentials to a file
    Export {
        /// What `mh auth host-id` prints on the other machine
        #[arg(long)]
        host_id: String,
        /// The file to make. It must not be there yet
        #[arg(long, default_value = "mh-credentials.json")]
        file: PathBuf,
    },
    /// Take the credentials from a file of `mh auth export`
    Import { file: PathBuf },
    /// Print the id of this machine
    HostId,
    /// Sign in for a server, and give it the credentials over the connection
    Push {
        /// The profile with the address of the server
        #[arg(long, default_value = "remote")]
        profile: String,
    },
}

impl From<Auth> for cli_auth::Request {
    fn from(auth: Auth) -> Self {
        match auth {
            Auth::Login { provider } => Self::Login(ProviderId(provider)),
            Auth::Export { host_id, file } => Self::Export {
                host: HostId(host_id),
                file,
            },
            Auth::Import { file } => Self::Import(file),
            Auth::HostId => Self::HostId,
            Auth::Push { .. } => Self::Push,
        }
    }
}

fn main() -> ExitCode {
    run(Args::parse()).unwrap_or_else(|error| {
        report(&error);
        ExitCode::FAILURE
    })
}

fn report(error: &anyhow::Error) {
    tracing::error!("{error:#}");
    #[cfg(all(feature = "gui", target_os = "macos"))]
    if mh_cli::app::is_opened() {
        return mh_cli::app::say(error);
    }
    let _ = writeln!(std::io::stderr(), "error: {error:#}");
}

#[cfg_attr(not(all(feature = "gui", target_os = "macos")), expect(unused_mut))]
fn run(mut args: Args) -> anyhow::Result<ExitCode> {
    let paths = Paths::from_env()?;
    paths
        .create()
        .context("cannot make the directories of mh")?;
    mh_cli::log::start(&paths.state, std::env::var("MH_LOG").ok().as_deref())?;
    #[cfg(all(feature = "gui", target_os = "macos"))]
    if args.command.is_none() && !args.no_directory && mh_cli::app::is_opened() {
        let error = mh_cli::app::start_again();
        tracing::warn!("mh goes on with the environment of the system: {error:#}");
        args.no_directory = true;
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot start the async runtime")?;
    #[cfg(feature = "gui")]
    if args.command.is_none() {
        let mut launch = Launch::new(paths.clone(), args.profile.clone());
        launch.no_directory = args.no_directory;
        if launch.has_window()? {
            return Ok(with_window(runtime, launch));
        }
    }
    let result = runtime.block_on(start(args, paths));
    runtime.shutdown_timeout(LAST_WAIT);
    result
}

/// The window system needs the main thread, so everything else runs on the threads of
/// tokio.
#[cfg(feature = "gui")]
fn with_window(runtime: tokio::runtime::Runtime, mut launch: Launch) -> ExitCode {
    let (ui, app) = ui_native_api::ui_thread();
    let (closed, is_closed) = tokio::sync::mpsc::unbounded_channel();
    launch.window = Some(mh_cli::Window {
        ui: ui.clone(),
        closed,
        notifier: None,
    });
    let handle = runtime.handle().clone();
    let (send, code) = std::sync::mpsc::channel();
    // Not `spawn` for the end: that has to wait for the runtime itself.
    std::thread::spawn(move || {
        let served = handle.block_on(handle.spawn(mh_cli::serve(launch, Some(is_closed))));
        let code = match served.map_err(anyhow::Error::from).flatten() {
            Ok(code) => code,
            Err(error) => {
                report(&error);
                1
            }
        };
        runtime.shutdown_timeout(LAST_WAIT);
        let _ = send.send(code);
        // On macOS, this is the end of the process.
        ui.quit(code);
    });
    app.run();
    code.recv().unwrap_or(1).into()
}

async fn start(args: Args, paths: Paths) -> anyhow::Result<ExitCode> {
    let launch = |profile| Launch::new(paths.clone(), profile);
    match args.command {
        Some(Command::Remote(command)) => remote(&paths, command),
        Some(Command::Daemon(daemon)) => {
            let (request, profile) = match daemon {
                Daemon::Start { profile } => (DaemonRequest::Start, profile),
                Daemon::Stop => (DaemonRequest::Stop, String::new()),
                Daemon::Restart => (DaemonRequest::Restart, String::new()),
                Daemon::Status => (DaemonRequest::Status, String::new()),
            };
            mh_cli::daemon(launch(profile), request).await
        }
        Some(Command::Auth(Auth::Push { profile })) => mh_cli::push(launch(profile)).await,
        Some(Command::Auth(auth)) => mh_cli::auth(&paths, auth.into()).await,
        None => {
            let mut launch = launch(args.profile);
            launch.no_directory = args.no_directory;
            Ok(mh_cli::serve(launch, None).await?.into())
        }
        Some(Command::Run {
            profile,
            session,
            cwd,
            image,
            prompt,
        }) => {
            let request = cli_run::Request {
                prompt,
                images: image,
                session: session.map(SessionId),
                cwd,
                // `run` finds that out from the profile.
                is_remote: false,
            };
            mh_cli::run(launch(profile), request).await
        }
    }
}
