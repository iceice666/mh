//! The terminals of the user: a shell in a pseudo terminal, and the state of its
//! screen for those who connect later.
//!
//! The specification is `plans/workspace.md`.

use std::collections::HashMap;
use std::io::{Read as _, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use contract_terminal::{
    Bytes, MAX_TERMINALS, MAX_WRITE, RequestKey, Result, TermItem, TermSize, TermStream,
    TerminalError, TerminalId, TerminalInfo, TerminalService,
};
use futures_util::StreamExt as _;
use futures_util::stream;
use mh_core::{Context, Manifest, Plugin, async_trait};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use term_screen::{Screen, Size};
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;

/// How many pieces of output a slow subscriber can be behind before it gets a new
/// snapshot in place of them.
const BEHIND: usize = 256;

#[derive(Default)]
pub struct TerminalPty {
    shell: Option<PathBuf>,
    activity: Arc<tokio::sync::RwLock<()>>,
    env: Vec<(String, String)>,
}

impl TerminalPty {
    /// A running operation holds a read lease until it has ended.
    pub fn idle(&self) -> Option<tokio::sync::OwnedRwLockWriteGuard<()>> {
        self.activity.clone().try_write_owned().ok()
    }

    /// Starts this program in place of the shell of the user. A test uses it, because
    /// the shell of a person has a prompt and settings of its own.
    pub fn with_shell(mut self, shell: PathBuf) -> Self {
        self.shell = Some(shell);
        self
    }

    /// Gives the shell these variables on top of those of mh.
    pub fn with_env(mut self, env: Vec<(String, String)>) -> Self {
        self.env = env;
        self
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn internal(error: impl std::fmt::Display) -> TerminalError {
    TerminalError::Internal(error.to_string())
}

fn pty_size(size: TermSize) -> PtySize {
    PtySize {
        rows: size.lines,
        cols: size.columns,
        pixel_width: 0,
        pixel_height: 0,
    }
}

fn grid(size: TermSize) -> Size {
    Size {
        columns: size.columns as usize,
        lines: size.lines as usize,
    }
}

/// What the screen shows, and whether the shell is still there.
struct State {
    screen: Screen,
    size: TermSize,
    /// `Some` after the shell ended, with its status.
    exited: Option<Option<i32>>,
}

struct Terminal {
    id: TerminalId,
    cwd: PathBuf,
    /// Held while output goes to the screen and to the subscribers, so that a snapshot
    /// and the output after it fit together.
    state: Mutex<State>,
    writer: Mutex<Box<dyn Write + Send>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    out: broadcast::Sender<TermItem>,
}

impl Terminal {
    /// Reads what the shell writes until it ends. It runs on a thread of its own.
    fn read(self: Arc<Self>, mut reader: Box<dyn std::io::Read + Send>, mut child: Child) {
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let n = match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            let bytes = &buffer[..n];
            let replies = {
                let mut state = lock(&self.state);
                state.screen.feed(bytes);
                // An error means that nobody watches.
                let _ = self.out.send(TermItem::Output(Bytes(bytes.to_vec())));
                state.screen.replies()
            };
            // The answers to what the program asked the terminal.
            if !replies.is_empty() {
                let mut writer = lock(&self.writer);
                let _ = writer.write_all(&replies).and_then(|()| writer.flush());
            }
        }
        let status = child.wait().ok().map(|status| status.exit_code() as i32);
        let mut state = lock(&self.state);
        state.exited = Some(status);
        let _ = self.out.send(TermItem::Exited(status));
    }

    /// The screen as it is now, and the output from now on.
    fn join(&self) -> (Vec<TermItem>, broadcast::Receiver<TermItem>) {
        let mut state = lock(&self.state);
        let snapshot = TermItem::Snapshot {
            size: state.size,
            data: Bytes(state.screen.snapshot()),
        };
        let mut first = vec![snapshot];
        first.extend(state.exited.map(TermItem::Exited));
        (first, self.out.subscribe())
    }

    fn info(&self) -> TerminalInfo {
        let state = lock(&self.state);
        TerminalInfo {
            id: self.id.clone(),
            cwd: self.cwd.clone(),
            size: state.size,
            title: state.screen.title(),
            has_exited: state.exited.is_some(),
        }
    }

    fn kill(&self) {
        // An error means that it has ended already.
        let _ = lock(&self.killer).kill();
    }
}

type Child = Box<dyn portable_pty::Child + Send + Sync>;

#[derive(Default)]
struct Terminals {
    shell: Option<PathBuf>,
    activity: Arc<tokio::sync::RwLock<()>>,
    env: Vec<(String, String)>,
    open: Mutex<HashMap<TerminalId, Arc<Terminal>>>,
    /// The keys of the requests that opened them.
    keys: Mutex<HashMap<RequestKey, TerminalId>>,
}

impl Terminals {
    fn get(&self, id: &TerminalId) -> Result<Arc<Terminal>> {
        lock(&self.open)
            .get(id)
            .cloned()
            .ok_or(TerminalError::NotFound)
    }

    /// Starts the shell. This blocks for a moment.
    fn start(&self, cwd: &Path, size: TermSize) -> Result<Arc<Terminal>> {
        let spawn = |error: &dyn std::fmt::Display| TerminalError::Spawn(error.to_string());
        if !cwd.is_dir() {
            return Err(TerminalError::Invalid(format!(
                "{} is not a directory",
                cwd.display()
            )));
        }
        let lease = self
            .activity
            .clone()
            .try_read_owned()
            .map_err(|_| internal("profile is reloading"))?;
        let pty = native_pty_system()
            .openpty(pty_size(size))
            .map_err(|e| spawn(&e))?;
        let shell = self.shell.clone();
        let shell = shell.or_else(|| std::env::var_os("SHELL").map(PathBuf::from));
        let shell = shell.unwrap_or_else(|| PathBuf::from("/bin/sh"));
        let mut command = CommandBuilder::new(&shell);
        // A login shell, as a terminal program starts it.
        command.arg("-l");
        command.cwd(cwd);
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        for (name, value) in &self.env {
            command.env(name, value);
        }
        let child = pty.slave.spawn_command(command).map_err(|e| spawn(&e))?;
        // The shell has its end now. With ours open, the reader would never see the end.
        drop(pty.slave);
        let reader = pty.master.try_clone_reader().map_err(|e| spawn(&e))?;
        let writer = pty.master.take_writer().map_err(|e| spawn(&e))?;
        let terminal = Arc::new(Terminal {
            id: TerminalId(uuid::Uuid::now_v7().to_string()),
            cwd: cwd.to_path_buf(),
            state: Mutex::new(State {
                screen: Screen::new(grid(size)),
                size,
                exited: None,
            }),
            writer: Mutex::new(writer),
            killer: Mutex::new(child.clone_killer()),
            master: Mutex::new(pty.master),
            out: broadcast::Sender::new(BEHIND),
        });
        let reading = terminal.clone();
        let thread = std::thread::Builder::new().name("terminal".into());
        thread
            .spawn(move || {
                let _lease = lease;
                reading.read(reader, child)
            })
            .map_err(|e| spawn(&e))?;
        Ok(terminal)
    }
}

#[async_trait]
impl Plugin for TerminalPty {
    fn manifest(&self) -> Manifest {
        Manifest::new("terminal-pty").provides::<dyn TerminalService>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let terminals = Arc::new(Terminals {
            shell: self.shell.clone(),
            activity: self.activity.clone(),
            env: self.env.clone(),
            ..Terminals::default()
        });
        // The terminals belong to this process, and end with it.
        let all = terminals.clone();
        ctx.effect(async move {
            let open: Vec<_> = lock(&all.open)
                .drain()
                .map(|(_, terminal)| terminal)
                .collect();
            for terminal in open {
                terminal.kill();
            }
        })?;
        ctx.provide::<dyn TerminalService>(terminals)?;
        Ok(())
    }
}

#[async_trait]
impl TerminalService for Terminals {
    async fn open(&self, cwd: PathBuf, size: TermSize, key: RequestKey) -> Result<TerminalId> {
        if let Some(id) = lock(&self.keys).get(&key).cloned() {
            return Ok(id);
        }
        if lock(&self.open).len() >= MAX_TERMINALS {
            return Err(TerminalError::TooMany);
        }
        // `~` is the home directory on this machine.
        let cwd = match cwd.strip_prefix("~").ok().zip(std::env::home_dir()) {
            Some((rest, home)) => home.join(rest),
            None => cwd,
        };
        let size = size.clamped();
        let terminal = self.start(&cwd, size)?;
        let id = terminal.id.clone();
        lock(&self.open).insert(id.clone(), terminal);
        lock(&self.keys).insert(key, id.clone());
        Ok(id)
    }

    async fn list(&self) -> Result<Vec<TerminalInfo>> {
        let mut all: Vec<TerminalInfo> = lock(&self.open).values().map(|t| t.info()).collect();
        // The ids sort by the time they were made.
        all.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(all)
    }

    async fn write(&self, terminal: TerminalId, data: Bytes) -> Result<()> {
        if data.0.len() > MAX_WRITE {
            return Err(TerminalError::Invalid(format!(
                "more than {MAX_WRITE} bytes at once"
            )));
        }
        let terminal = self.get(&terminal)?;
        // A shell that reads nothing would block the thread of the request.
        let written = tokio::task::spawn_blocking(move || {
            let mut writer = lock(&terminal.writer);
            writer.write_all(&data.0).and_then(|()| writer.flush())
        });
        // An error means that the shell has ended, which the subscription says.
        let _ = written.await.map_err(internal)?;
        Ok(())
    }

    async fn resize(&self, terminal: TerminalId, size: TermSize) -> Result<()> {
        let terminal = self.get(&terminal)?;
        let size = size.clamped();
        let mut state = lock(&terminal.state);
        if state.size == size {
            return Ok(());
        }
        lock(&terminal.master)
            .resize(pty_size(size))
            .map_err(internal)?;
        state.screen.resize(grid(size));
        state.size = size;
        let _ = terminal.out.send(TermItem::Resized(size));
        Ok(())
    }

    async fn close(&self, terminal: TerminalId) -> Result<()> {
        let closed = lock(&self.open).remove(&terminal);
        lock(&self.keys).retain(|_, id| *id != terminal);
        if let Some(terminal) = closed {
            terminal.kill();
        }
        Ok(())
    }

    async fn subscribe(&self, terminal: TerminalId) -> Result<TermStream> {
        let terminal = self.get(&terminal)?;
        let (first, output) = terminal.join();
        let state = (terminal, first.into_iter(), output, false);
        let items = stream::unfold(
            state,
            |(terminal, mut first, mut output, ended)| async move {
                if let Some(item) = first.next() {
                    let ended = ended || matches!(item, TermItem::Exited(_));
                    return Some((item, (terminal, first, output, ended)));
                }
                // Nothing follows the end of the shell.
                if ended {
                    return None;
                }
                match output.recv().await {
                    Ok(item) => {
                        let ended = matches!(item, TermItem::Exited(_));
                        Some((item, (terminal, first, output, ended)))
                    }
                    // Too slow for the output: the screen as it is now takes its place.
                    Err(RecvError::Lagged(_)) => {
                        let (again, output) = terminal.join();
                        let mut again = again.into_iter();
                        let item = again.next()?;
                        Some((item, (terminal, again, output, false)))
                    }
                    Err(RecvError::Closed) => None,
                }
            },
        );
        Ok(items.boxed())
    }
}
