//! `mh daemon`: a profile without a window that goes on in the background, also after a
//! crash and a restart of the machine. launchd or systemd runs it.

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Output};
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail, ensure};
use mh_profile::Paths;
use rpc_server::RpcServer;
use tokio::net::TcpStream;

use crate::run::{Launch, all};

/// How long the program can take until a client can connect.
const START: Duration = Duration::from_secs(20);
/// Longer than the program needs to stop its plugins.
const STOP: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(50);

const LABEL: &str = "dev.mh.daemon";
const UNIT: &str = "mh.service";

/// What the service gets from the environment of `mh daemon start`. No keys: the file of
/// the service is not a place for them.
const VARIABLES: [&str; 10] = [
    "HOME",
    "PATH",
    "SHELL",
    "LANG",
    "LC_ALL",
    "MH_LOG",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
];

#[derive(Clone, Copy, Debug)]
pub enum Request {
    Start,
    Stop,
    Restart,
    Status,
}

/// `mh daemon ...`. Only `Start` uses the profile.
pub async fn daemon(launch: Launch, request: Request) -> anyhow::Result<ExitCode> {
    let manager = Manager::of_this_system(&launch.paths)?;
    let log = log_file(&launch.paths);
    if let Request::Start = request {
        start(&launch, &manager, &log).await?;
        return Ok(ExitCode::SUCCESS);
    }
    if !manager.file.exists() {
        println!("There is no daemon. `mh daemon start` makes one");
        return Ok(match request {
            Request::Status => ExitCode::FAILURE,
            _ => ExitCode::SUCCESS,
        });
    }
    match request {
        Request::Start => unreachable!("it was handled above"),
        Request::Stop => {
            manager.remove().await?;
            println!("The daemon has stopped, and does not start again by itself");
        }
        Request::Restart => {
            clear(&log)?;
            manager.restart().await?;
            let pid = running(&manager, &log).await?;
            println!("The daemon runs again as the process {pid}");
        }
        Request::Status => {
            let file = manager.file.display();
            match manager.pid()? {
                Some(pid) => println!("The daemon runs as the process {pid} ({file})"),
                None => {
                    println!("The daemon does not run ({file})\n{}", tail(&log));
                    return Ok(ExitCode::FAILURE);
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// The process of the daemon, when there is one.
pub fn pid(paths: &Paths) -> Option<u32> {
    let manager = Manager::of_this_system(paths).ok()?;
    let is_there = manager.file.exists();
    is_there.then(|| manager.pid().ok().flatten()).flatten()
}

async fn start(launch: &Launch, manager: &Manager, log: &Path) -> anyhow::Result<()> {
    if let Some(pid) = manager.pid()? {
        bail!("the daemon already runs as the process {pid}. See `mh daemon restart` and `stop`");
    }
    let address = address(launch)?;
    if TcpStream::connect(address).await.is_ok() {
        bail!("another program already listens on {address}: stop it, or change `bind`");
    }
    let directory = std::env::home_dir().context("cannot find the home directory")?;
    let service = Service {
        program: std::env::current_exe().context("cannot find the program mh")?,
        profile: launch.profile.clone(),
        directory,
        log: log.to_path_buf(),
        environment: environment(),
    };
    // One that crashes all the time has no process, but it is there.
    if manager.file.exists() {
        manager.remove().await?;
    }
    clear(log)?;
    manager.install(&service)?;
    let ready = async {
        let pid = running(manager, log).await?;
        let begin = Instant::now();
        while TcpStream::connect(address).await.is_err() {
            still_runs(manager, log)?;
            ensure!(begin.elapsed() < START, "nobody listens on {address}");
            tokio::time::sleep(POLL).await;
        }
        anyhow::Ok(pid)
    };
    let pid = match ready.await {
        Ok(pid) => pid,
        Err(error) => {
            // It would try again and again.
            let removed = manager.remove().await;
            removed.context("cannot remove the daemon, which did not start")?;
            return Err(error.context("the daemon did not start"));
        }
    };
    println!("The daemon runs as the process {pid} and listens on {address}");
    println!("Connect to it with `mh --profile remote`. Each session chooses its directory");
    if let Some(note) = manager.note() {
        println!("{note}");
    }
    Ok(())
}

/// Where the clients of the profile connect. Also finds the mistakes in the profile.
fn address(launch: &Launch) -> anyhow::Result<SocketAddr> {
    let (name, profile) = (&launch.profile, launch.read()?);
    let plugins = profile.plugins(&launch.table.names()).map_err(all)?;
    if plugins.iter().any(|plugin| plugin.name == "ui-shell") {
        bail!("the profile `{name}` has a window, so it cannot run in the background");
    }
    launch.plugins(|_| true)?;
    let mut servers = plugins.iter().filter(|plugin| plugin.name == "rpc-server");
    let Some(server) = servers.next() else {
        bail!("the profile `{name}` has no plugin `rpc-server`, so nobody could connect to it");
    };
    Ok(RpcServer::new(&server.config, &launch.paths.config)?.address())
}

fn environment() -> Vec<(String, String)> {
    let values = VARIABLES.iter().filter_map(|name| {
        let value = std::env::var(name).ok()?;
        // The files have lines.
        (!value.contains(char::is_control)).then(|| (name.to_string(), value))
    });
    values.collect()
}

/// What the service writes to stderr. Its own log starts later, and does not have the
/// reason why a start failed.
fn log_file(paths: &Paths) -> PathBuf {
    paths.state.join("daemon.log")
}

fn clear(log: &Path) -> anyhow::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    let file = options.write(true).create(true).truncate(true).mode(0o600);
    let cleared = file.open(log);
    cleared.with_context(|| format!("cannot write the file {}", log.display()))?;
    Ok(())
}

fn tail(log: &Path) -> String {
    let text = std::fs::read(log).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(10)..].join("\n")
}

/// Waits for the process.
async fn running(manager: &Manager, log: &Path) -> anyhow::Result<u32> {
    let begin = Instant::now();
    loop {
        if let Some(pid) = manager.pid()? {
            return Ok(pid);
        }
        still_runs(manager, log)?;
        ensure!(begin.elapsed() < START, "it has no process");
        tokio::time::sleep(POLL).await;
    }
}

/// An error when the program has said why it ended.
fn still_runs(manager: &Manager, log: &Path) -> anyhow::Result<()> {
    let said = tail(log);
    ensure!(said.is_empty() || manager.pid()?.is_some(), "{said}");
    Ok(())
}

/// What runs in the background, and how.
struct Service {
    program: PathBuf,
    profile: String,
    /// Not one for sessions: a client chooses that for each of them.
    directory: PathBuf,
    log: PathBuf,
    environment: Vec<(String, String)>,
}

impl Service {
    /// A property list of launchd.
    fn agent(&self) -> String {
        let string = |text: &str| format!("<string>{}</string>", xml(text));
        let mut variables = String::new();
        for (name, value) in &self.environment {
            let _ = write!(variables, "\n    <key>{name}</key>{}", string(value));
        }
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array>{program}<string>--no-directory</string><string>--profile</string>{profile}</array>
  <key>WorkingDirectory</key>{directory}
  <key>EnvironmentVariables</key>
  <dict>{variables}
  </dict>
  <key>StandardErrorPath</key>{log}
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
</dict>
</plist>
"#,
            program = string(&self.program.to_string_lossy()),
            profile = string(&self.profile),
            directory = string(&self.directory.to_string_lossy()),
            log = string(&self.log.to_string_lossy()),
        )
    }

    /// A unit of systemd.
    fn unit(&self) -> String {
        let mut variables = String::new();
        for (name, value) in &self.environment {
            let _ = writeln!(
                variables,
                "Environment={}",
                quoted(&format!("{name}={value}"))
            );
        }
        // Only a command has variables with `$`.
        let argument = |text: &str| quoted(text).replace('$', "$$");
        format!(
            "[Unit]\n\
             Description=mh, a coding agent\n\
             \n\
             [Service]\n\
             ExecStart={program} --no-directory --profile {profile}\n\
             WorkingDirectory={directory}\n\
             {variables}\
             StandardError=append:{log}\n\
             Restart=on-failure\n\
             RestartSec=5\n\
             \n\
             [Install]\n\
             WantedBy=default.target\n",
            program = argument(&self.program.to_string_lossy()),
            profile = argument(&self.profile),
            directory = percent(&self.directory.to_string_lossy()),
            log = percent(&self.log.to_string_lossy()),
        )
    }
}

fn xml(text: &str) -> String {
    let text = text.replace('&', "&amp;");
    text.replace('<', "&lt;").replace('>', "&gt;")
}

/// `%` begins a specifier of systemd.
fn percent(text: &str) -> String {
    text.replace('%', "%%")
}

fn quoted(text: &str) -> String {
    let text = percent(text).replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{text}\"")
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Launchd,
    Systemd,
}

/// What runs the services of the user.
struct Manager {
    kind: Kind,
    /// The description of the service. The daemon is there when the file is.
    file: PathBuf,
}

impl Manager {
    fn of_this_system(paths: &Paths) -> anyhow::Result<Self> {
        let (kind, file) = match cfg!(target_os = "macos") {
            true => {
                let home = std::env::home_dir().context("cannot find the home directory")?;
                let dir = home.join("Library/LaunchAgents");
                (Kind::Launchd, dir.join(format!("{LABEL}.plist")))
            }
            false => {
                let config = paths.config.parent().unwrap_or(&paths.config);
                (Kind::Systemd, config.join("systemd/user").join(UNIT))
            }
        };
        Ok(Self { kind, file })
    }

    fn domain(&self) -> String {
        format!("gui/{}", rustix::process::getuid().as_raw())
    }

    /// The process of the service, or `None` when it has none.
    fn pid(&self) -> anyhow::Result<Option<u32>> {
        let pid = match self.kind {
            Kind::Launchd => {
                let service = format!("{}/{LABEL}", self.domain());
                let output = output("launchctl", &["print", &service])?;
                if !output.status.success() {
                    // It does not know the service.
                    return Ok(None);
                }
                let text = String::from_utf8_lossy(&output.stdout).into_owned();
                let mut lines = text.lines().map(str::trim);
                let pid = lines.find_map(|line| line.strip_prefix("pid = "));
                pid.map(ToString::to_string)
            }
            Kind::Systemd => {
                let show = ["--user", "show", UNIT, "--property=MainPID", "--value"];
                Some(run("systemctl", &show)?)
            }
        };
        let pid = pid.and_then(|pid| pid.trim().parse().ok());
        Ok(pid.filter(|pid| *pid != 0))
    }

    /// Writes the file and starts the service.
    fn install(&self, service: &Service) -> anyhow::Result<()> {
        let text = match self.kind {
            Kind::Launchd => service.agent(),
            Kind::Systemd => service.unit(),
        };
        let shown = self.file.display();
        let dir = self.file.parent().context("the file has a directory")?;
        std::fs::create_dir_all(dir)
            .and_then(|()| std::fs::write(&self.file, text))
            .with_context(|| format!("cannot write the file {shown}"))?;
        let started = self.load();
        if started.is_err() {
            let _ = std::fs::remove_file(&self.file);
        }
        started
    }

    fn load(&self) -> anyhow::Result<()> {
        let file = self.file.to_string_lossy();
        match self.kind {
            Kind::Launchd => {
                run("launchctl", &["bootstrap", &self.domain(), &file])?;
            }
            Kind::Systemd => {
                run("systemctl", &["--user", "daemon-reload"])?;
                // By its path, because systemd can have another `XDG_CONFIG_HOME`.
                run("systemctl", &["--user", "enable", &file])?;
                run("systemctl", &["--user", "restart", UNIT])?;
            }
        }
        Ok(())
    }

    /// Stops the service, and waits for its end.
    async fn unload(&self) -> anyhow::Result<()> {
        match self.kind {
            Kind::Launchd => {
                let service = format!("{}/{LABEL}", self.domain());
                let is_known =
                    || anyhow::Ok(output("launchctl", &["print", &service])?.status.success());
                if !is_known()? {
                    return Ok(());
                }
                // It can say that the work is still in progress.
                let result = run("launchctl", &["bootout", &service]);
                let begin = Instant::now();
                while is_known()? {
                    if begin.elapsed() > STOP {
                        return result.and(Err(anyhow::anyhow!("the daemon does not stop")));
                    }
                    tokio::time::sleep(POLL).await;
                }
            }
            Kind::Systemd => {
                run("systemctl", &["--user", "disable", "--now", UNIT])?;
            }
        }
        Ok(())
    }

    async fn remove(&self) -> anyhow::Result<()> {
        self.unload().await?;
        let shown = self.file.display();
        // `disable` already removes a file that systemd only had a link to.
        if let Err(error) = std::fs::remove_file(&self.file)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(error).with_context(|| format!("cannot remove the file {shown}"));
        }
        if self.kind == Kind::Systemd {
            run("systemctl", &["--user", "daemon-reload"])?;
        }
        Ok(())
    }

    async fn restart(&self) -> anyhow::Result<()> {
        match self.kind {
            // `kickstart -k` does not let the program end its turns.
            Kind::Launchd => {
                self.unload().await?;
                self.load()
            }
            Kind::Systemd => run("systemctl", &["--user", "restart", UNIT]).map(drop),
        }
    }

    /// What the user has to know in addition.
    fn note(&self) -> Option<String> {
        if self.kind == Kind::Launchd {
            return None;
        }
        let show = ["show-user", "--property=Linger", "--value"];
        let user = rustix::process::getuid().as_raw().to_string();
        let linger = run("loginctl", &[&show[..], &[&user]].concat()).ok()?;
        (linger.trim() == "no").then(|| {
            "It stops when you log out. `loginctl enable-linger` keeps it running".to_string()
        })
    }
}

fn output(program: &str, args: &[&str]) -> anyhow::Result<Output> {
    let output = Command::new(program).args(args).output();
    output.with_context(|| {
        format!("cannot run `{program}`. Without it, use `mh --profile server` in a terminal")
    })
}

/// Returns what the program wrote.
fn run(program: &str, args: &[&str]) -> anyhow::Result<String> {
    let output = output(program, args)?;
    let error = String::from_utf8_lossy(&output.stderr);
    ensure!(
        output.status.success(),
        "`{program} {}` failed: {}",
        args.join(" "),
        error.trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service() -> Service {
        Service {
            program: "/opt/a \"b\" $c 100%/mh".into(),
            profile: "server".into(),
            directory: "/home/u/a & b 5%".into(),
            log: "/state/daemon.log".into(),
            environment: vec![("PATH".into(), "/bin:/x\\y<z>%".into())],
        }
    }

    #[test]
    fn a_unit_of_systemd() {
        let unit = service().unit();
        for line in [
            r#"ExecStart="/opt/a \"b\" $$c 100%%/mh" --no-directory --profile "server""#,
            "WorkingDirectory=/home/u/a & b 5%%",
            r#"Environment="PATH=/bin:/x\\y<z>%%""#,
            "StandardError=append:/state/daemon.log",
        ] {
            assert!(unit.lines().any(|l| l == line), "no `{line}` in:\n{unit}");
        }
    }

    #[test]
    fn an_agent_of_launchd() {
        let agent = service().agent();
        for part in [
            "<string>/opt/a \"b\" $c 100%/mh</string><string>--no-directory</string><string>--profile</string><string>server</string>",
            "<string>/home/u/a &amp; b 5%</string>",
            "<key>PATH</key><string>/bin:/x\\y&lt;z&gt;%</string>",
        ] {
            assert!(agent.contains(part), "no `{part}` in:\n{agent}");
        }
    }
}
