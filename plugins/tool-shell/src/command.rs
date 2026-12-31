use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::process::ExitStatusExt as _;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use contract_tools::{ShellWrapper, ToolCx, ToolOutput};
use rustix::process::{Pid, Signal, kill_process_group};
use tokio::net::unix::pipe::Receiver;
use tokio::process::{Child, Command};

/// In seconds.
pub const DEFAULT_TIMEOUT: u64 = 120;
pub const MAX_TIMEOUT: u64 = 3600;

/// The most output that is kept, in bytes. The rest is read, so that the command goes
/// on, and dropped.
const MAX_OUTPUT: usize = 16 * 1024 * 1024;

/// The processes of a command. They end when this is dropped, which is also how a call
/// is cancelled.
struct Group(Pid);

impl Drop for Group {
    fn drop(&mut self) {
        // An error means that all of them have ended.
        let _ = kill_process_group(self.0, Signal::KILL);
    }
}

pub async fn run(
    command: &str,
    timeout: u64,
    cx: &ToolCx,
    wrapper: Option<&ShellWrapper>,
) -> io::Result<ToolOutput> {
    let (mut child, pipe) = start(command, cx, wrapper)?;
    let pid = child
        .id()
        .and_then(|pid| Pid::from_raw(pid.try_into().ok()?));
    let group = Group(pid.ok_or_else(|| io::Error::other("the shell has no pid"))?);

    let mut output = Output::new(cx);
    let limit = Duration::from_secs(timeout);
    let ended = tokio::time::timeout(limit, follow(&mut child, &pipe, &mut output)).await;
    drop(group);
    let note = match ended {
        Ok(status) => describe(status?),
        Err(_) => Some(format!("stopped after {timeout} seconds")),
    };
    Ok(output.finish(note))
}

fn start(
    command: &str,
    cx: &ToolCx,
    wrapper: Option<&ShellWrapper>,
) -> io::Result<(Child, Receiver)> {
    let shell = "/bin/sh";
    let mut process = match wrapper {
        Some(wrapper) => {
            let mut process = Command::new(&wrapper.program);
            process.args(&wrapper.args).arg(shell);
            process
        }
        None => Command::new(shell),
    };
    // One pipe for both, so that the lines stay in their order.
    let (reader, writer) = io::pipe()?;
    let child = process
        .args(["-c", command])
        .current_dir(&cx.cwd)
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer)
        .process_group(0)
        .kill_on_drop(true)
        .spawn()?;
    // The `Command` is gone here, and with it our own ends for writing.
    Ok((child, Receiver::from_owned_fd(OwnedFd::from(reader))?))
}

/// Reads until the shell ends. Something that it left in the background can keep the
/// pipe open, so the end of the pipe does not count.
async fn follow(
    child: &mut Child,
    pipe: &Receiver,
    output: &mut Output<'_>,
) -> io::Result<ExitStatus> {
    let mut buffer = vec![0; 64 * 1024];
    let mut is_open = true;
    loop {
        tokio::select! {
            status = child.wait() => {
                // What was written before the end is still in the pipe.
                while let Ok(n) = pipe.try_read(&mut buffer) && n > 0 && !output.is_full() {
                    output.add(&buffer[..n]);
                }
                return status;
            }
            ready = pipe.readable(), if is_open => {
                ready?;
                match pipe.try_read(&mut buffer) {
                    Ok(0) => is_open = false,
                    Ok(n) => output.add(&buffer[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(e),
                }
            }
        }
    }
}

/// `None` for a success.
fn describe(status: ExitStatus) -> Option<String> {
    match (status.code(), status.signal()) {
        (Some(0), _) => None,
        (Some(code), _) => Some(format!("exit code {code}")),
        (None, Some(signal)) => Some(format!("ended by signal {signal}")),
        (None, None) => Some("ended without an exit code".to_string()),
    }
}

struct Output<'a> {
    cx: &'a ToolCx,
    bytes: Vec<u8>,
    /// How many of `bytes` went to the progress.
    shown: usize,
    /// Whether something was dropped.
    is_cut: bool,
}

impl<'a> Output<'a> {
    fn new(cx: &'a ToolCx) -> Self {
        Self {
            cx,
            bytes: Vec::new(),
            shown: 0,
            is_cut: false,
        }
    }

    fn is_full(&self) -> bool {
        self.bytes.len() >= MAX_OUTPUT
    }

    fn add(&mut self, new: &[u8]) {
        let room = MAX_OUTPUT - self.bytes.len();
        self.is_cut |= new.len() > room;
        self.bytes.extend_from_slice(&new[..new.len().min(room)]);
        // A character can be cut in the middle. Its first part waits for the rest.
        let fresh = &self.bytes[self.shown..];
        let end = match std::str::from_utf8(fresh) {
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            _ => fresh.len(),
        };
        if end > 0 {
            let text = String::from_utf8_lossy(&fresh[..end]);
            self.cx.progress.send(text);
            self.shown += end;
        }
    }

    /// `problem` is why the command did not succeed.
    fn finish(self, problem: Option<String>) -> ToolOutput {
        let mut text = String::from_utf8_lossy(&self.bytes).into_owned();
        let mut note = |note: &str| {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&format!("[{note}]"));
        };
        if self.is_cut || self.bytes.len() >= MAX_OUTPUT {
            note(&format!("the output after {MAX_OUTPUT} bytes was dropped"));
        }
        match &problem {
            Some(problem) => note(problem),
            None if self.bytes.is_empty() => note("no output"),
            None => {}
        }
        ToolOutput {
            is_error: problem.is_some(),
            ..ToolOutput::ok(text)
        }
    }
}
