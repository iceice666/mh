use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::process::ExitStatusExt as _;
use std::path::Path;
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
    let (mut child, pipe) = spawn(command, &cx.cwd, wrapper)?;
    let group = Group(pid_of(&child)?);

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

/// Starts `/bin/sh -c <command>` in the directory, in a process group of its own, with
/// one pipe for stdout and stderr. The same launcher serves the commands of the model
/// and the background jobs.
pub fn spawn(
    command: &str,
    cwd: &Path,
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
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer)
        .process_group(0)
        .kill_on_drop(true)
        .spawn()?;
    // The `Command` is gone here, and with it our own ends for writing.
    Ok((child, Receiver::from_owned_fd(OwnedFd::from(reader))?))
}

/// The process group of a child that [`spawn`] started.
pub fn pid_of(child: &Child) -> io::Result<Pid> {
    child
        .id()
        .and_then(|pid| Pid::from_raw(pid.try_into().ok()?))
        .ok_or_else(|| io::Error::other("the shell has no pid"))
}

/// Sends a kill to a whole process group. An error means that nothing is left in it.
pub fn kill(pgid: Pid) {
    let _ = kill_process_group(pgid, Signal::KILL);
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
pub fn describe(status: ExitStatus) -> Option<String> {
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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use contract_session::{AgentId, SessionId, TurnId};
    use contract_tools::{Policy, ProgressSink, ToolFilter};
    use mh_core::CancellationToken;
    use rustix::process::test_kill_process_group;

    use super::*;

    /// The directory of a test, made fresh.
    fn dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn cx(cwd: &Path) -> ToolCx {
        ToolCx {
            session: SessionId::new("s"),
            agent: AgentId::new("a"),
            turn: TurnId::new("t"),
            cwd: cwd.to_path_buf(),
            allowed: ToolFilter::All,
            cancel: CancellationToken::new(),
            progress: ProgressSink::new(|_| {}),
            parent: None,
            policy: Policy::default(),
        }
    }

    /// Reads a whole pipe to its end.
    async fn drain(pipe: Receiver) -> usize {
        let mut buffer = vec![0; 64 * 1024];
        let mut all = 0;
        loop {
            match pipe.readable().await {
                Ok(()) => {}
                Err(_) => return all,
            }
            match pipe.try_read(&mut buffer) {
                Ok(0) => return all,
                Ok(n) => all += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(_) => return all,
            }
        }
    }

    async fn until_gone(pid: i32) {
        let start = Instant::now();
        loop {
            let group = Pid::from_raw(pid);
            let alive = group.is_some_and(|group| test_kill_process_group(group).is_ok());
            if !alive {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "pid {pid} still runs"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_process_starts_and_its_status_is_waited_for() {
        let dir = dir();
        let (mut child, pipe) = spawn("echo ready; exit 7", dir.path(), None).unwrap();
        let status = tokio::time::timeout(Duration::from_secs(10), child.wait())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(status.code(), Some(7));
        assert_eq!(describe(status).as_deref(), Some("exit code 7"));
        let mut text = String::new();
        let mut buffer = vec![0; 1024];
        while let Ok(n) = pipe.try_read(&mut buffer) {
            if n == 0 {
                break;
            }
            text.push_str(&String::from_utf8_lossy(&buffer[..n]));
        }
        assert_eq!(text, "ready\n");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_shell_and_the_children_are_in_one_process_group() {
        let dir = dir();
        let shell_file = dir.path().join("shell.pid");
        let child_file = dir.path().join("child.pid");
        let command = "echo $$ > shell.pid; sleep 30 & echo $! > child.pid; wait";
        let (mut child, _pipe) = spawn(command, dir.path(), None).unwrap();
        let group = pid_of(&child).unwrap();
        let start = Instant::now();
        while std::fs::read_to_string(&child_file)
            .unwrap_or_default()
            .is_empty()
        {
            assert!(start.elapsed() < Duration::from_secs(10), "no child pid");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let shell = std::fs::read_to_string(&shell_file).unwrap();
        let child_pid = std::fs::read_to_string(&child_file).unwrap();
        assert_eq!(shell.trim(), group.as_raw_nonzero().get().to_string());
        let group_of = |pid: &str| {
            let output = std::process::Command::new("ps")
                .args(["-o", "pgid=", "-p", pid.trim()])
                .output()
                .unwrap();
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };
        assert_eq!(group_of(&shell), group_of(&child_pid));
        // Dropping the group kills both of them.
        kill(group);
        let status = tokio::time::timeout(Duration::from_secs(10), child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(status.code().is_none(), "the shell was killed by a signal");
        let _ = std::fs::remove_file(shell_file);
        let child_pid: i32 = child_pid.trim().parse().unwrap();
        until_gone(child_pid).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_full_pipe_does_not_block_a_command() {
        let dir = dir();
        // A pipe holds about 64 KB. This writes much more than that before it ends.
        let command = "head -c 3000000 /dev/zero | tr '\\0' x; echo done > done";
        let (mut child, pipe) = spawn(command, dir.path(), None).unwrap();
        let output = tokio::time::timeout(Duration::from_secs(20), async {
            let read = drain(pipe);
            let waited = async {
                while !dir.path().join("done").exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            tokio::join!(read, waited)
        })
        .await
        .unwrap();
        assert_eq!(output.0, 3_000_000);
        let status = child.wait().await.unwrap();
        assert_eq!(status.code(), Some(0));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn dropping_the_group_cancels_and_reaps_the_command() {
        let dir = dir();
        let pid_file = dir.path().join("pid");
        let (mut child, _pipe) = spawn("echo $$ > pid; sleep 30", dir.path(), None).unwrap();
        let group = pid_of(&child).unwrap();
        let start = Instant::now();
        while std::fs::read_to_string(&pid_file)
            .unwrap_or_default()
            .is_empty()
        {
            assert!(start.elapsed() < Duration::from_secs(10), "no pid");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        kill(group);
        let status = tokio::time::timeout(Duration::from_secs(10), child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(status.code().is_none());
        until_gone(pid).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_foreground_tool_still_uses_the_same_launcher_and_cwd() {
        let dir = dir();
        let cwd = dir.path().canonicalize().unwrap();
        let cx = cx(&cwd);
        let output = run("pwd", 5, &cx, None).await.unwrap();
        assert_eq!(output, ToolOutput::ok(format!("{}\n", cwd.display())));

        // A launcher gets the shell and the command as it was approved.
        let launcher = ShellWrapper {
            program: PathBuf::from("/usr/bin/env"),
            args: vec!["MH_TOOL_SHELL_TEST=on".into()],
        };
        let output = run(
            "printf '%s:%s' \"$MH_TOOL_SHELL_TEST\" \"${PWD##*/}\"",
            5,
            &cx,
            Some(&launcher),
        )
        .await
        .unwrap();
        let name = cwd.file_name().unwrap().to_string_lossy();
        assert_eq!(output, ToolOutput::ok(format!("on:{name}")));
    }
}
