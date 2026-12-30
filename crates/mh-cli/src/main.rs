use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Context as _;
use clap::{Parser, Subcommand};
use contract_auth::{HostId, ProviderId};
use contract_session::SessionId;
use mh_cli::{Launch, Table};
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
        prompt: String,
    },
    /// Sign in with ChatGPT, for this machine or for another one
    #[command(subcommand)]
    Auth(Auth),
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
    let args = Args::parse();
    let result = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot start the async runtime")
        .and_then(|runtime| {
            let result = runtime.block_on(start(args));
            runtime.shutdown_timeout(LAST_WAIT);
            result
        });
    result.unwrap_or_else(|error| {
        let _ = writeln!(std::io::stderr(), "error: {error:#}");
        ExitCode::FAILURE
    })
}

async fn start(args: Args) -> anyhow::Result<ExitCode> {
    let paths = Paths::from_env()?;
    paths
        .create()
        .context("cannot make the directories of mh")?;
    mh_cli::log::start(&paths.state, std::env::var("MH_LOG").ok().as_deref())?;
    let launch = |profile| Launch {
        table: Table::built_in(),
        paths: paths.clone(),
        profile,
    };
    match args.command {
        Some(Command::Auth(Auth::Push { profile })) => mh_cli::push(launch(profile)).await,
        Some(Command::Auth(auth)) => mh_cli::auth(&paths, auth.into()).await,
        None => mh_cli::serve(launch(args.profile)).await,
        Some(Command::Run {
            profile,
            session,
            prompt,
        }) => {
            let request = cli_run::Request {
                prompt,
                session: session.map(SessionId),
                cwd: Some(std::env::current_dir().context("cannot find the working directory")?),
                // `run` finds that out from the profile.
                is_remote: false,
            };
            mh_cli::run(launch(profile), request).await
        }
    }
}
