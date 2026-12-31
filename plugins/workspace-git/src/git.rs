//! Runs the `git` of the machine. No library: the settings, hooks and signatures of the
//! user work as in a terminal.

use std::ffi::OsStr;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use contract_workspace::WorkspaceError;
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;

/// A command that reads. A snapshot of a large directory can take longer, see
/// [`SLOW`].
const LIMIT: Duration = Duration::from_secs(30);
/// The first snapshot of a large directory, or a commit with slow hooks.
pub const SLOW: Duration = Duration::from_secs(300);

/// The tree without any file. A repository without a commit is compared with it.
pub const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

pub struct Output {
    pub stdout: Vec<u8>,
    pub stderr: String,
    pub code: Option<i32>,
}

impl Output {
    pub fn is_ok(&self) -> bool {
        self.code == Some(0)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).trim_end().to_string()
    }

    /// The names of a list that ends each one with a zero byte.
    pub fn names(&self) -> Vec<String> {
        let parts = self.stdout.split(|byte| *byte == 0);
        let names = parts.filter(|part| !part.is_empty());
        names
            .map(|part| String::from_utf8_lossy(part).into_owned())
            .collect()
    }
}

/// One call of git.
pub struct Git {
    command: Command,
    input: Option<Vec<u8>>,
    limit: Duration,
}

/// Starts git. It has the variables of mh, and these on top of them.
#[derive(Clone, Default)]
pub struct Runner {
    pub env: Vec<(String, String)>,
}

impl Runner {
    /// git in `dir`, for the repository that `dir` is in.
    pub fn git(&self, dir: &Path) -> Git {
        let mut command = Command::new("git");
        command.current_dir(dir);
        // The variables of a hook or of an outer git must not point elsewhere.
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_PREFIX"] {
            command.env_remove(name);
        }
        // Nobody can answer a question, and paths come as they are.
        command.env("GIT_TERMINAL_PROMPT", "0");
        command.envs(self.env.iter().map(|(name, value)| (name, value)));
        command.args(["-c", "core.quotepath=false"]);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command.kill_on_drop(true);
        Git {
            command,
            input: None,
            limit: LIMIT,
        }
    }

    /// git with the files of `dir`, and with a git directory that is not the one of
    /// the user.
    pub fn shadow(&self, git_dir: &Path, dir: &Path) -> Git {
        let call = self.git(dir);
        call.arg("--git-dir")
            .arg(git_dir)
            .arg("--work-tree")
            .arg(dir)
    }
}

impl Git {
    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.command.arg(arg);
        self
    }

    pub fn args<I: IntoIterator<Item = S>, S: AsRef<OsStr>>(mut self, args: I) -> Self {
        self.command.args(args);
        self
    }

    /// For a command that only reads the repository of the user: it writes no index,
    /// so it does not wait for a git command that the agent runs.
    pub fn reading(mut self) -> Self {
        self.command.env("GIT_OPTIONAL_LOCKS", "0");
        self
    }

    pub fn input(mut self, input: Vec<u8>) -> Self {
        self.input = Some(input);
        self.command.stdin(Stdio::piped());
        self
    }

    pub fn slow(mut self) -> Self {
        self.limit = SLOW;
        self
    }

    /// Runs it. A status that is not zero is no error here.
    pub async fn output(mut self) -> Result<Output, WorkspaceError> {
        let mut child = self.command.spawn().map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => WorkspaceError::NoGit,
            _ => WorkspaceError::Internal(format!("cannot start git: {error}")),
        })?;
        let input = self.input.take();
        let mut stdin = child.stdin.take();
        let work = async {
            // Together with the reading: git can write before it has read everything.
            let write = async {
                if let (Some(input), Some(stdin)) = (input, stdin.as_mut()) {
                    let _ = stdin.write_all(&input).await;
                }
                drop(stdin);
            };
            let (_, output) = tokio::join!(write, child.wait_with_output());
            output
        };
        let output = tokio::time::timeout(self.limit, work).await;
        let output = output
            .map_err(|_| WorkspaceError::Git("git took too long and was stopped".to_string()))?
            .map_err(|error| WorkspaceError::Internal(format!("cannot run git: {error}")))?;
        Ok(Output {
            stdout: output.stdout,
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            code: output.status.code(),
        })
    }

    /// Runs it. Anything but success is an error with what git said.
    pub async fn run(self) -> Result<Output, WorkspaceError> {
        let output = self.output().await?;
        match output.is_ok() {
            true => Ok(output),
            false => Err(refused(&output)),
        }
    }
}

/// What git said, as an error.
pub fn refused(output: &Output) -> WorkspaceError {
    let said = match output.stderr.is_empty() {
        true => output.text(),
        false => output.stderr.clone(),
    };
    if said.contains("not a git repository") {
        return WorkspaceError::NotARepo;
    }
    WorkspaceError::Git(match said.is_empty() {
        true => format!("git ended with the status {:?}", output.code),
        false => said,
    })
}
