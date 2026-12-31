//! Background commands: the jobs that `tool-shell` runs for a session.
//!
//! The process and its output belong to the agent side. A window and remote clients
//! only read the state and ask it to stop. The specification is the A part of
//! `plans/execution.md`.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use contract_session::{SessionId, Timestamp};
use futures_util::stream::BoxStream;
use mh_core::{Context, Event, Notification};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

/// The name of the Service in the config and in RPC.
pub const TOOLS_JOBS: &str = "tools.jobs";

/// The most bytes that one read returns.
pub const MAX_JOB_READ: usize = 32 * 1024;

/// The most output that is kept for one job, in bytes. The rest is read and dropped.
pub const MAX_JOB_OUTPUT: usize = 1024 * 1024;

/// The most jobs of one session that run at the same time.
pub const MAX_JOBS_PER_SESSION: usize = 3;

/// The most jobs of all sessions that run at the same time in one runtime.
pub const MAX_JOBS: usize = 12;

/// The default deadline of a background job, in seconds.
pub const DEFAULT_JOB_TIMEOUT: u64 = 30 * 60;

/// The longest deadline of a background job, in seconds.
pub const MAX_JOB_TIMEOUT: u64 = 2 * 60 * 60;

/// The most ended jobs that are kept for one session.
pub const MAX_ENDED_JOBS: usize = 10;

/// The most output that all kept jobs can hold at the same time, in bytes.
pub const MAX_TOTAL_JOB_OUTPUT: usize = 64 * 1024 * 1024;

/// Names one background command. It is never used again.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JobId(pub String);

impl JobId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where a job is. It ends exactly once and never goes back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    /// The command was accepted, and its process is about to start.
    Starting,
    /// The command runs.
    Running,
    /// The command ended, one way or another.
    Ended,
}

/// How a job ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobEnd {
    /// The command exited with code 0.
    Exited,
    /// The command exited with a code that is not 0.
    ExitCode(i32),
    /// A signal ended the command, and not because somebody asked for it.
    Signal(i32),
    /// The process could not be started.
    StartFailed(String),
    /// Somebody stopped it: the user, or the model through `shell_stop`.
    Stopped,
    /// The deadline passed.
    TimedOut,
    /// It stopped because the session was deleted, the plugin was unloaded, or the
    /// runtime shut down.
    Interrupted,
    /// After a restart, the end of the job cannot be known.
    Unknown,
}

impl JobEnd {
    /// How the end is shown to the user and the model.
    pub fn text(&self) -> String {
        match self {
            Self::Exited => "exit 0".to_string(),
            Self::ExitCode(code) => format!("exit code {code}"),
            Self::Signal(signal) => format!("ended by signal {signal}"),
            Self::StartFailed(why) => format!("could not start: {why}"),
            Self::Stopped => "stopped".to_string(),
            Self::TimedOut => "timed out".to_string(),
            Self::Interrupted => "interrupted".to_string(),
            Self::Unknown => "unknown".to_string(),
        }
    }

    /// Whether the command ended by itself, without an error.
    pub fn is_success(&self) -> bool {
        matches!(self, Self::Exited)
    }
}

/// One background command of a session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobInfo {
    pub id: JobId,
    pub session: SessionId,
    pub command: String,
    /// The directory that the command runs in.
    pub cwd: PathBuf,
    pub state: JobState,
    /// `None` while the job runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<JobEnd>,
    pub started_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<Timestamp>,
    /// The deadline of the command, in seconds.
    pub timeout: u64,
    /// How many bytes of output the command has written so far, including those that
    /// were dropped.
    pub output: u64,
    /// How many bytes at the start of the output are no longer kept.
    pub dropped: u64,
}

impl JobInfo {
    /// The state and the end in a few words, like `running` or `stopped`.
    pub fn state_text(&self) -> String {
        state_text(self.state, self.end.as_ref())
    }
}

/// The state and the end in a few words.
pub fn state_text(state: JobState, end: Option<&JobEnd>) -> String {
    match (state, end) {
        (JobState::Starting, _) => "starting".to_string(),
        (JobState::Running, _) => "running".to_string(),
        (_, Some(end)) => match end {
            JobEnd::Exited => "ended: exit 0".to_string(),
            end => format!("ended: {}", end.text()),
        },
        (JobState::Ended, None) => "ended".to_string(),
    }
}

/// What one read of a job's output gives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRead {
    /// The output from the cursor on, at most [`MAX_JOB_READ`] bytes.
    pub text: String,
    /// Where the next read starts.
    pub next: u64,
    /// How many bytes between the cursor and the start of the output kept were
    /// dropped and are not in `text`.
    pub dropped: u64,
    /// How many bytes of output the command has written so far.
    pub total: u64,
    /// There is more output after this page now.
    pub more: bool,
    pub state: JobState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<JobEnd>,
}

impl JobRead {
    /// The state and the end in a few words.
    pub fn state_text(&self) -> String {
        state_text(self.state, self.end.as_ref())
    }
}

/// What a subscription to the jobs of a session delivers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobsItem {
    /// All jobs that are kept for the session now. Every subscription starts with
    /// this, also after a reconnection. A client reads the output of each job from
    /// the cursor it had.
    Snapshot(Vec<JobInfo>),
    /// One job changed: it started, ended, or its state is different.
    Changed(JobInfo),
    /// A job is not kept any more.
    Removed(JobId),
}

pub type JobStream = BoxStream<'static, JobsItem>;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobError {
    /// There is no such job in this session.
    #[error("this session has no such job")]
    NotFound,
    /// The server does not take this request from this client.
    #[error("{0}")]
    Refused(String),
    /// This server does not offer the jobs of its sessions.
    #[error("the server does not export `{0}`")]
    NotExported(String),
    /// The connection to the server failed.
    #[error("{0}")]
    Transport(String),
    #[error("{0}")]
    Internal(String),
}

/// The background commands of the sessions. Local for the agent; `tool-shell` owns the
/// processes, and `rpc-client` forwards to a server.
///
/// Every method checks that the job belongs to `session`. A fork or a child session
/// does not own the jobs of the session it came from.
#[async_trait]
pub trait ShellJobs: Send + Sync {
    /// The jobs of the session that are kept, the oldest first.
    async fn list(&self, session: SessionId) -> Result<Vec<JobInfo>, JobError>;

    /// The output after `cursor`. A cursor before the oldest output kept gets a note of
    /// the bytes that were dropped.
    async fn read(&self, session: SessionId, job: JobId, cursor: u64) -> Result<JobRead, JobError>;

    /// Stops a job and waits until it is gone. A job that already ended stays as it
    /// ended. The same call twice gives the same answer.
    async fn stop(&self, session: SessionId, job: JobId) -> Result<JobInfo, JobError>;

    /// The jobs of the session now, then each change. The stream starts with a
    /// [`JobsItem::Snapshot`] every time, also when it is subscribed again after a lost
    /// connection.
    async fn watch(&self, session: SessionId) -> Result<JobStream, JobError>;
}

/// `tools.jobs`: asks who owns the background commands of this process. `tool-shell`
/// answers in a process with the agent; `rpc-client` answers with the jobs of the
/// server. Without an answer there are no job controls in the window.
pub struct JobsWatch {
    pub answer: mpsc::UnboundedSender<Arc<dyn ShellJobs>>,
}

impl fmt::Debug for JobsWatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JobsWatch")
    }
}

impl Event for JobsWatch {
    const NAME: &'static str = "tools.jobs";
    type Mode = Notification;
}

/// Asks the plugins of this process for [`ShellJobs`]. `None` when nobody answers.
pub async fn find_jobs(ctx: &Context) -> Option<Arc<dyn ShellJobs>> {
    let (answer, mut answers) = mpsc::unbounded_channel();
    ctx.emit(JobsWatch { answer }).await;
    answers.try_recv().ok()
}

/// `session.deleted`: a session and its child sessions are gone. A plugin that keeps
/// something for a session stops and removes it. Handlers run before the deletion
/// returns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionDeleted {
    pub session: SessionId,
}

impl Event for SessionDeleted {
    const NAME: &'static str = "session.deleted";
    type Mode = Notification;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ends_say_what_happened() {
        assert_eq!(JobEnd::Exited.text(), "exit 0");
        assert_eq!(JobEnd::ExitCode(3).text(), "exit code 3");
        assert_eq!(JobEnd::TimedOut.text(), "timed out");
        assert!(JobEnd::Exited.is_success());
        assert!(!JobEnd::Stopped.is_success());
    }

    #[test]
    fn the_state_and_the_end_are_words() {
        let mut info = JobInfo {
            id: JobId::new("j"),
            session: SessionId::new("s"),
            command: "sleep 1".into(),
            cwd: "/".into(),
            state: JobState::Running,
            end: None,
            started_at: Timestamp(0),
            ended_at: None,
            timeout: 10,
            output: 0,
            dropped: 0,
        };
        assert_eq!(info.state_text(), "running");
        info.state = JobState::Ended;
        info.end = Some(JobEnd::Stopped);
        assert_eq!(info.state_text(), "ended: stopped");
    }
}
