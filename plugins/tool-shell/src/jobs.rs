//! The background commands of the sessions.
//!
//! A job is a shell started by `command::spawn`. The shell and everything it starts are
//! one process group. A driver task drains the output pipe into a ring that keeps the
//! last [`MAX_JOB_OUTPUT`] bytes, waits for the shell, and records how it ended. A
//! second task carries the deadline.
//!
//! Limits:
//! - A runtime that is killed with `SIGKILL` (or crashes) cannot stop its jobs. They
//!   keep running and are not adopted after a restart: their record is marked
//!   [`JobEnd::Unknown`] and the process id is never stored.
//! - A child that leaves the process group (for example with `setsid`) is not reached
//!   by the group kill. The shell still ends and the job is recorded as ended, but that
//!   child cannot be confirmed gone. `tool-shell` does not claim it in that case.
//!
//! The specification is the A part of `plans/execution.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use contract_session::{SessionId, Timestamp};
use contract_tools::{
    JobEnd, JobError, JobId, JobInfo, JobRead, JobState, JobStream, JobsItem, MAX_ENDED_JOBS,
    MAX_JOB_OUTPUT, MAX_JOB_READ, MAX_JOBS, MAX_JOBS_PER_SESSION, MAX_TOTAL_JOB_OUTPUT, ShellJobs,
    ShellWrapper,
};
use futures_util::StreamExt as _;
use futures_util::stream;
use mh_core::CancellationToken;
use rustix::process::Pid;
use tokio::net::unix::pipe::Receiver;
use tokio::process::Child;
use tokio::sync::{broadcast, watch};
use uuid::Uuid;

use crate::command;

/// The file in the data directory that remembers the jobs over a restart.
const SAVED: &str = "shell-jobs.json";

/// How long a stop waits for the shell to be reaped. A shell that cannot be killed in
/// this time is not confirmed gone; this is a limit that is shown to the user in
/// `plans/agent.md`.
const REAP_WAIT: Duration = Duration::from_secs(10);

/// The most changes a watcher can fall behind before it gets a new snapshot.
const CHANGES: usize = 512;

#[derive(Clone)]
pub struct Jobs {
    shared: Arc<Inner>,
}

impl Jobs {
    /// `data_dir` is where the small record of the jobs is kept, so that a job that was
    /// running when the process died can be marked unknown after a restart. Without
    /// one, nothing is written.
    pub fn new(
        background: bool,
        data_dir: Option<PathBuf>,
        activity: Arc<tokio::sync::RwLock<()>>,
    ) -> Self {
        let inner = Arc::new(Inner {
            activity,
            background,
            store: data_dir,
            state: Mutex::new(State::default()),
            changes: broadcast::channel(CHANGES).0,
            stop: CancellationToken::new(),
        });
        let jobs = Self { shared: inner };
        jobs.load();
        jobs
    }

    pub fn is_enabled(&self) -> bool {
        self.shared.background
    }

    /// Starts a command and returns its job. A failure to start is a job that ended with
    /// [`JobEnd::StartFailed`], and it does not take a place of the running ones.
    pub async fn start(
        &self,
        session: SessionId,
        command_text: String,
        cwd: PathBuf,
        timeout: u64,
        wrapper: Option<&ShellWrapper>,
    ) -> Result<JobInfo, StartError> {
        let started = self.begin_start(session, command_text, cwd, timeout, wrapper)?;
        // A cancellation point after the process has started. If the caller drops this
        // future before it returns the id, the job was never handed out: kill it and
        // forget it.
        tokio::task::yield_now().await;
        Ok(started.deliver())
    }

    /// Starts the process, and keeps a guard that reclaims it unless [`Started::deliver`]
    /// says that its id was handed out.
    fn begin_start(
        &self,
        session: SessionId,
        command_text: String,
        cwd: PathBuf,
        timeout: u64,
        wrapper: Option<&ShellWrapper>,
    ) -> Result<Started, StartError> {
        let inner = &self.shared;
        if !inner.background {
            return Err(StartError::Disabled);
        }
        let lease = inner
            .activity
            .clone()
            .try_read_owned()
            .map_err(|_| StartError::Disabled)?;
        let job = {
            let mut state = lock(&inner.state);
            let active: Vec<_> = state
                .jobs
                .values()
                .filter(|job| job.is_active())
                .cloned()
                .collect();
            if active.len() >= MAX_JOBS {
                return Err(StartError::Limit(MAX_JOBS));
            }
            let in_session = active.iter().filter(|job| job.session == session).count();
            if in_session >= MAX_JOBS_PER_SESSION {
                return Err(StartError::SessionLimit(MAX_JOBS_PER_SESSION));
            }
            let id = JobId::new(Uuid::now_v7().to_string());
            let info = JobInfo {
                id: id.clone(),
                session: session.clone(),
                command: command_text.clone(),
                cwd: cwd.clone(),
                state: JobState::Starting,
                end: None,
                started_at: Timestamp::now(),
                ended_at: None,
                timeout,
                output: 0,
                dropped: 0,
            };
            let created = state.next_created;
            state.next_created += 1;
            let job = Arc::new(Job::new(info, created));
            state.jobs.insert(id, job.clone());
            job
        };
        let mut started = Started {
            inner: inner.clone(),
            job: job.clone(),
            delivered: false,
        };
        let spawned = command::spawn(&command_text, &cwd, wrapper);
        let (child, pipe) = match spawned {
            Ok(spawned) => spawned,
            Err(error) => {
                // The failed start keeps its record, with no id handed out yet.
                started.delivered = true;
                inner.finish(&job, JobEnd::StartFailed(error.to_string()));
                inner.mark_reaped(&job);
                return Ok(started);
            }
        };
        let pgid = match command::pid_of(&child) {
            Ok(pid) => pid,
            Err(error) => {
                // `kill_on_drop` ends the shell when `child` is dropped.
                drop(child);
                started.delivered = true;
                inner.finish(&job, JobEnd::StartFailed(error.to_string()));
                inner.mark_reaped(&job);
                return Ok(started);
            }
        };
        job.pgid
            .store(pgid.as_raw_nonzero().get(), Ordering::SeqCst);
        {
            let state = lock(&inner.state);
            let mut job_state = lock(&job.state);
            job_state.info.state = JobState::Running;
            let info = job_state.info.clone();
            drop(job_state);
            let _ = inner
                .changes
                .send((job.session.clone(), JobsItem::Changed(info)));
            inner.save(&state);
        }
        inner.spawn_driver(job.clone(), child, pipe, lease);
        inner.spawn_deadline(job.clone());
        Ok(started)
    }

    /// Stops every job of a session and waits until the processes are gone. Then the
    /// records of the session are removed. Used when the session is deleted.
    pub async fn stop_session(&self, session: &SessionId) {
        let inner = &self.shared;
        let active: Vec<Arc<Job>> = {
            let state = lock(&inner.state);
            let matching = state.jobs.values();
            matching
                .filter(|job| job.session == *session && job.is_active())
                .cloned()
                .collect()
        };
        for job in &active {
            inner.finish(job, JobEnd::Interrupted);
            inner.kill_job(job);
        }
        let reaps = active.into_iter().map(|job| {
            let inner = inner.clone();
            async move { inner.wait_reaped(&job).await }
        });
        futures_util::future::join_all(reaps).await;

        let removed = {
            let mut state = lock(&inner.state);
            let ids: Vec<JobId> = state
                .jobs
                .values()
                .filter(|job| job.session == *session)
                .map(|job| job.id.clone())
                .collect();
            let mut removed = Vec::new();
            for id in ids {
                if let Some(job) = state.jobs.remove(&id) {
                    release(&mut state, &job);
                    removed.push(id);
                }
            }
            inner.save(&state);
            removed
        };
        for id in removed {
            let _ = inner.changes.send((session.clone(), JobsItem::Removed(id)));
        }
    }

    /// Stops all jobs and waits until they are gone. Used when the plugin is unloaded
    /// or the runtime shuts down.
    pub async fn shutdown(&self) {
        let inner = &self.shared;
        inner.stop.cancel();
        let active: Vec<Arc<Job>> = {
            let state = lock(&inner.state);
            state
                .jobs
                .values()
                .filter(|job| job.is_active())
                .cloned()
                .collect()
        };
        for job in &active {
            inner.finish(job, JobEnd::Interrupted);
            inner.kill_job(job);
        }
        let reaps = active.into_iter().map(|job| {
            let inner = inner.clone();
            async move { inner.wait_reaped(&job).await }
        });
        futures_util::future::join_all(reaps).await;
    }

    fn load(&self) {
        let inner = &self.shared;
        let Some(dir) = &inner.store else {
            return;
        };
        let path = dir.join(SAVED);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return,
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "cannot read the jobs of before");
                return;
            }
        };
        let saved: Vec<JobInfo> = match serde_json::from_str(&text) {
            Ok(saved) => saved,
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "the saved jobs cannot be read");
                return;
            }
        };
        let now = Timestamp::now();
        let mut state = lock(&inner.state);
        let mut saved = saved;
        saved.sort_by_key(|info| info.started_at);
        for mut info in saved {
            // The process id was not saved, so nothing is adopted. What was running
            // when the process died cannot be confirmed.
            if info.state != JobState::Ended || info.end.is_none() {
                info.state = JobState::Ended;
                info.end = Some(JobEnd::Unknown);
                info.ended_at = Some(now);
            }
            info.output = 0;
            info.dropped = 0;
            let created = state.next_created;
            state.next_created += 1;
            let job = Arc::new(Job::ended(info, created));
            state.jobs.insert(job.id.clone(), job);
        }
        inner.prune_all(&mut state);
        inner.save(&state);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartError {
    /// The plugin is not configured to run background commands, or this is `mh run`.
    Disabled,
    /// All jobs of the runtime are in use.
    Limit(usize),
    /// All jobs of this session are in use.
    SessionLimit(usize),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disabled => f.write_str("background commands are not enabled here"),
            Self::Limit(max) => write!(f, "already {max} background commands are running"),
            Self::SessionLimit(max) => {
                write!(
                    f,
                    "this session already has {max} background commands running"
                )
            }
        }
    }
}

impl std::error::Error for StartError {}

struct Inner {
    activity: Arc<tokio::sync::RwLock<()>>,
    background: bool,
    store: Option<PathBuf>,
    state: Mutex<State>,
    changes: broadcast::Sender<(SessionId, JobsItem)>,
    stop: CancellationToken,
}

#[derive(Default)]
struct State {
    jobs: BTreeMap<JobId, Arc<Job>>,
    /// The bytes of output kept by all jobs.
    total: usize,
    next_created: u64,
}

struct Job {
    id: JobId,
    session: SessionId,
    created: u64,
    /// The process group, once the shell started. 0 before that.
    pgid: AtomicI32,
    /// The bytes of output kept, for the accounting of the whole runtime.
    buffered: AtomicUsize,
    deadline: CancellationToken,
    state: Mutex<JobStateInner>,
}

struct JobStateInner {
    info: JobInfo,
    /// The output kept, and the absolute offset of `bytes[0]`.
    bytes: Vec<u8>,
    base: u64,
    /// True when the shell was reaped and the rest of its group killed.
    reaped: watch::Sender<bool>,
}

impl Job {
    fn new(info: JobInfo, created: u64) -> Self {
        let (reaped, _) = watch::channel(false);
        Self {
            id: info.id.clone(),
            session: info.session.clone(),
            created,
            pgid: AtomicI32::new(0),
            buffered: AtomicUsize::new(0),
            deadline: CancellationToken::new(),
            state: Mutex::new(JobStateInner {
                info,
                bytes: Vec::new(),
                base: 0,
                reaped,
            }),
        }
    }

    fn ended(info: JobInfo, created: u64) -> Self {
        let job = Self::new(info, created);
        job.mark_reaped();
        job
    }

    fn info(&self) -> JobInfo {
        lock(&self.state).info.clone()
    }

    fn is_active(&self) -> bool {
        matches!(
            lock(&self.state).info.state,
            JobState::Starting | JobState::Running
        )
    }

    fn is_ended(&self) -> bool {
        lock(&self.state).info.state == JobState::Ended
    }

    fn mark_reaped(&self) {
        lock(&self.state).reaped.send_replace(true);
    }
}

/// A job whose process has started, but whose id was not handed out yet. Dropping it
/// before [`Started::deliver`] kills the process group and forgets the job.
struct Started {
    inner: Arc<Inner>,
    job: Arc<Job>,
    delivered: bool,
}

impl Started {
    fn deliver(mut self) -> JobInfo {
        self.delivered = true;
        self.job.info()
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        if !self.delivered {
            self.inner.discard(&self.job);
        }
    }
}

impl Inner {
    fn list_for(&self, state: &State, session: &SessionId) -> Vec<JobInfo> {
        let mut jobs: Vec<&Arc<Job>> = state
            .jobs
            .values()
            .filter(|job| job.session == *session)
            .collect();
        jobs.sort_by_key(|job| job.created);
        jobs.into_iter().map(|job| job.info()).collect()
    }

    fn snapshot(&self, session: &SessionId) -> Vec<JobInfo> {
        let state = lock(&self.state);
        self.list_for(&state, session)
    }

    fn push_output(&self, job: &Arc<Job>, new: &[u8]) {
        let mut state = lock(&self.state);
        if !state.jobs.contains_key(&job.id) {
            return;
        }
        let mut job_state = lock(&job.state);
        job_state.info.output += new.len() as u64;
        job_state.bytes.extend_from_slice(new);
        let mut delta = new.len() as isize;
        if job_state.bytes.len() > MAX_JOB_OUTPUT {
            let excess = job_state.bytes.len() - MAX_JOB_OUTPUT;
            job_state.bytes.drain(..excess);
            job_state.base += excess as u64;
            delta -= excess as isize;
        }
        job_state.info.dropped = job_state.base;
        job.buffered.store(job_state.bytes.len(), Ordering::SeqCst);
        drop(job_state);
        state.total = state.total.saturating_add_signed(delta);
        if state.total > MAX_TOTAL_JOB_OUTPUT {
            let removed = self.prune_total(&mut state, Some(&job.id));
            if !removed.is_empty() {
                self.save(&state);
            }
            drop(state);
            for (session, id) in removed {
                let _ = self.changes.send((session, JobsItem::Removed(id)));
            }
        }
    }

    /// Writes how a job ended, once. A job that already ended keeps its end.
    fn finish(&self, job: &Arc<Job>, end: JobEnd) -> JobInfo {
        let mut state = lock(&self.state);
        let info = {
            let mut job_state = lock(&job.state);
            if job_state.info.state == JobState::Ended {
                return job_state.info.clone();
            }
            job_state.info.state = JobState::Ended;
            job_state.info.end = Some(end);
            job_state.info.ended_at = Some(Timestamp::now());
            job_state.info.clone()
        };
        job.deadline.cancel();
        if !state.jobs.contains_key(&job.id) {
            return info;
        }
        let _ = self
            .changes
            .send((job.session.clone(), JobsItem::Changed(info.clone())));
        let mut removed = self.prune_session(&mut state, &job.session);
        if state.total > MAX_TOTAL_JOB_OUTPUT {
            removed.extend(self.prune_total(&mut state, None));
        }
        self.save(&state);
        drop(state);
        for (session, id) in removed {
            let _ = self.changes.send((session, JobsItem::Removed(id)));
        }
        info
    }

    /// Kills and forgets a job whose start was cancelled before its id was returned.
    fn discard(&self, job: &Arc<Job>) {
        self.kill_job(job);
        job.deadline.cancel();
        let mut state = lock(&self.state);
        let was_known = state.jobs.remove(&job.id).is_some();
        release(&mut state, job);
        {
            let mut job_state = lock(&job.state);
            if job_state.info.state != JobState::Ended {
                job_state.info.state = JobState::Ended;
                job_state.info.end = Some(JobEnd::Interrupted);
                job_state.info.ended_at = Some(Timestamp::now());
                job_state.bytes.clear();
                job_state.base = job_state.info.output;
            }
        }
        if was_known {
            self.save(&state);
            drop(state);
            let _ = self
                .changes
                .send((job.session.clone(), JobsItem::Removed(job.id.clone())));
        }
    }

    fn kill_job(&self, job: &Arc<Job>) {
        let raw = job.pgid.load(Ordering::SeqCst);
        if raw > 0
            && let Some(pid) = Pid::from_raw(raw)
        {
            command::kill(pid);
        }
    }

    fn mark_reaped(&self, job: &Arc<Job>) {
        job.mark_reaped();
    }

    async fn wait_reaped(&self, job: &Arc<Job>) {
        let mut rx = lock(&job.state).reaped.subscribe();
        if *rx.borrow_and_update() {
            return;
        }
        let waited = tokio::time::timeout(REAP_WAIT, rx.wait_for(|reaped| *reaped)).await;
        match waited {
            Ok(Ok(_)) => {}
            Ok(Err(_)) => {}
            Err(_) => tracing::warn!(job = %job.id, "the process did not end in time"),
        }
    }

    fn spawn_driver(
        self: &Arc<Self>,
        job: Arc<Job>,
        mut child: Child,
        pipe: Receiver,
        lease: tokio::sync::OwnedRwLockReadGuard<()>,
    ) {
        let inner = self.clone();
        tokio::spawn(async move {
            let _lease = lease;
            let mut buffer = vec![0u8; 64 * 1024];
            let mut is_open = true;
            loop {
                tokio::select! {
                    status = child.wait() => {
                        // What was written before the end can still be in the pipe.
                        if is_open {
                            loop {
                                match pipe.try_read(&mut buffer) {
                                    Ok(0) => break,
                                    Ok(n) => inner.push_output(&job, &buffer[..n]),
                                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                                    Err(_) => break,
                                }
                            }
                        }
                        // Nothing that the shell left behind may keep running.
                        inner.kill_job(&job);
                        let end = match status {
                            Ok(status) => match (status.code(), status.signal()) {
                                (Some(0), _) => JobEnd::Exited,
                                (Some(code), _) => JobEnd::ExitCode(code),
                                (None, Some(signal)) => JobEnd::Signal(signal),
                                (None, None) => JobEnd::Unknown,
                            },
                            Err(error) => {
                                tracing::warn!(%error, job = %job.id, "cannot tell how the shell ended");
                                JobEnd::Unknown
                            }
                        };
                        inner.finish(&job, end);
                        inner.mark_reaped(&job);
                        return;
                    }
                    ready = pipe.readable(), if is_open => {
                        match ready {
                            Err(_) => is_open = false,
                            Ok(()) => {
                                loop {
                                    match pipe.try_read(&mut buffer) {
                                        Ok(0) => {
                                            is_open = false;
                                            break;
                                        }
                                        Ok(n) => inner.push_output(&job, &buffer[..n]),
                                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                                        Err(_) => {
                                            is_open = false;
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });
    }

    fn spawn_deadline(self: &Arc<Self>, job: Arc<Job>) {
        let inner = self.clone();
        let token = job.deadline.clone();
        let timeout = lock(&job.state).info.timeout;
        tokio::spawn(async move {
            tokio::select! {
                () = token.cancelled() => return,
                () = tokio::time::sleep(Duration::from_secs(timeout)) => {}
            }
            inner.finish(&job, JobEnd::TimedOut);
            inner.kill_job(&job);
        });
    }

    fn prune_session(&self, state: &mut State, session: &SessionId) -> Vec<(SessionId, JobId)> {
        let mut removed = Vec::new();
        let mut ended: Vec<Arc<Job>> = state
            .jobs
            .values()
            .filter(|job| job.session == *session && job.is_ended())
            .cloned()
            .collect();
        ended.sort_by_key(|job| job.created);
        while ended.len() > MAX_ENDED_JOBS {
            let job = ended.remove(0);
            if let Some(job) = state.jobs.remove(&job.id) {
                release(state, &job);
                removed.push((job.session.clone(), job.id.clone()));
            }
        }
        removed
    }

    fn prune_all(&self, state: &mut State) -> Vec<(SessionId, JobId)> {
        let sessions: BTreeSet<SessionId> =
            state.jobs.values().map(|job| job.session.clone()).collect();
        let mut removed = Vec::new();
        for session in sessions {
            removed.extend(self.prune_session(state, &session));
        }
        removed.extend(self.prune_total(state, None));
        removed
    }

    /// Removes the oldest ended jobs until the kept output fits again.
    fn prune_total(&self, state: &mut State, keep: Option<&JobId>) -> Vec<(SessionId, JobId)> {
        let mut removed = Vec::new();
        while state.total > MAX_TOTAL_JOB_OUTPUT {
            let oldest = state
                .jobs
                .values()
                .filter(|job| job.is_ended() && keep != Some(&job.id))
                .min_by_key(|job| job.created)
                .cloned();
            let Some(oldest) = oldest else {
                break;
            };
            if let Some(job) = state.jobs.remove(&oldest.id) {
                release(state, &job);
                removed.push((job.session.clone(), job.id.clone()));
            }
        }
        removed
    }

    fn read(&self, session: &SessionId, id: &JobId, cursor: u64) -> Result<JobRead, JobError> {
        let job = {
            let state = lock(&self.state);
            state
                .jobs
                .get(id)
                .filter(|job| job.session == *session)
                .cloned()
        };
        let job = job.ok_or(JobError::NotFound)?;
        let job_state = lock(&job.state);
        let total = job_state.info.output;
        if cursor > total {
            return Err(JobError::Internal(
                "the cursor is past the end of the output".to_string(),
            ));
        }
        let base = job_state.base;
        let start = cursor.max(base);
        let dropped = start - cursor;
        let bytes = &job_state.bytes;
        let offset = (start - base) as usize;
        let mut from = offset;
        let mut end = (offset + MAX_JOB_READ).min(bytes.len());
        // A character can be cut in the middle. Skip its first part at the front and
        // stop before one at the end.
        let is_middle = |byte: &u8| byte & 0b1100_0000 == 0b1000_0000;
        while from < end && is_middle(&bytes[from]) {
            from += 1;
        }
        if let Err(error) = std::str::from_utf8(&bytes[from..end])
            && error.error_len().is_none()
        {
            end = from + error.valid_up_to();
        }
        let text = String::from_utf8_lossy(&bytes[from..end]).into_owned();
        let start = base + from as u64;
        let next = start + (end - from) as u64;
        let more = next < total;
        Ok(JobRead {
            text,
            next,
            dropped: dropped + (from - offset) as u64,
            total,
            more,
            state: job_state.info.state,
            end: job_state.info.end.clone(),
        })
    }

    fn save(&self, state: &State) {
        let Some(dir) = &self.store else {
            return;
        };
        let mut list: Vec<JobInfo> = state.jobs.values().map(|job| job.info()).collect();
        list.sort_by_key(|info| info.started_at);
        for info in &mut list {
            // The output is not here. Only what is needed to say that the job was.
            info.output = 0;
            info.dropped = 0;
        }
        if let Err(error) = write_saved(dir, &list) {
            tracing::warn!(%error, "cannot save the jobs");
        }
    }
}

fn write_saved(dir: &Path, list: &[JobInfo]) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let path = dir.join(SAVED);
    let temp = dir.join(format!("{SAVED}.tmp"));
    let text = serde_json::to_vec(list).map_err(io::Error::other)?;
    fs::write(&temp, text)?;
    fs::set_permissions(&temp, fs::Permissions::from_mode(0o600))?;
    fs::rename(&temp, &path)?;
    Ok(())
}

/// Drops a job out of the map and gives its output space back. The caller holds the
/// state lock.
fn release(state: &mut State, job: &Arc<Job>) {
    let bytes = job.buffered.swap(0, Ordering::SeqCst);
    state.total = state.total.saturating_sub(bytes);
    job.deadline.cancel();
    let mut job_state = lock(&job.state);
    job_state.bytes.clear();
    job_state.base = job_state.info.output;
    job_state.info.dropped = job_state.info.output;
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[async_trait::async_trait]
impl ShellJobs for Jobs {
    async fn list(&self, session: SessionId) -> Result<Vec<JobInfo>, JobError> {
        Ok(self.shared.snapshot(&session))
    }

    async fn read(&self, session: SessionId, job: JobId, cursor: u64) -> Result<JobRead, JobError> {
        self.shared.read(&session, &job, cursor)
    }

    async fn stop(&self, session: SessionId, job: JobId) -> Result<JobInfo, JobError> {
        let inner = &self.shared;
        let found = {
            let state = lock(&inner.state);
            state
                .jobs
                .get(&job)
                .filter(|found| found.session == session)
                .cloned()
        };
        let found = found.ok_or(JobError::NotFound)?;
        inner.finish(&found, JobEnd::Stopped);
        inner.kill_job(&found);
        inner.wait_reaped(&found).await;
        Ok(found.info())
    }

    async fn watch(&self, session: SessionId) -> Result<JobStream, JobError> {
        let inner = self.shared.clone();
        let changes = inner.changes.subscribe();
        let snapshot = JobsItem::Snapshot(inner.snapshot(&session));
        let stream = stream::unfold(
            (inner, changes, session, Some(snapshot)),
            |(inner, mut changes, session, mut first)| async move {
                if let Some(item) = first.take() {
                    return Some((item, (inner, changes, session, None)));
                }
                loop {
                    if inner.stop.is_cancelled() {
                        return None;
                    }
                    tokio::select! {
                        () = inner.stop.cancelled() => return None,
                        got = changes.recv() => match got {
                            Ok((of_session, item)) if of_session == session => {
                                return Some((item, (inner, changes, session, None)));
                            }
                            Ok(_) => {}
                            Err(broadcast::error::RecvError::Lagged(_)) => {
                                let snapshot = JobsItem::Snapshot(inner.snapshot(&session));
                                return Some((snapshot, (inner, changes, session, None)));
                            }
                            Err(broadcast::error::RecvError::Closed) => return None,
                        }
                    }
                }
            },
        );
        Ok(stream.boxed())
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn pid_alive(pid: &str) -> bool {
        std::process::Command::new("kill")
            .args(["-0", pid])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    }

    async fn until_dead(pid: &str) {
        let start = Instant::now();
        while pid_alive(pid) {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "pid {pid} still runs"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn a_background_job_holds_off_reload_until_reaped() {
        let shell = crate::ToolShell::default().with_background(true);
        let jobs = Jobs::new(shell.background, None, shell.activity.clone());
        let dir = tempfile::tempdir().unwrap();
        let session = SessionId::new("s");
        let start = || {
            jobs.start(
                session.clone(),
                "sleep 30".into(),
                dir.path().to_path_buf(),
                60,
                None,
            )
        };
        let reload = shell.idle().unwrap();
        assert!(matches!(start().await, Err(StartError::Disabled)));
        drop(reload);
        let job = start().await.unwrap();
        assert_eq!(job.state, JobState::Running);
        assert!(shell.idle().is_none());
        jobs.stop(session.clone(), job.id).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), shell.activity.write())
            .await
            .map(drop)
            .expect("the job releases its lease after it exits");
        assert!(shell.idle().is_some());
        jobs.shutdown().await;
    }

    /// A1: a start that is cancelled after the process started and before the id is
    /// handed out reclaims the process group and leaves no job behind.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_start_before_the_id_is_returned_is_reclaimed() {
        let dir = tempfile::tempdir().unwrap();
        let jobs = Jobs::new(true, None, Arc::default());
        let pid_file = dir.path().join("pid");
        let command = format!("echo $$ > {}; sleep 30", pid_file.display());
        let started = jobs
            .begin_start(
                SessionId::new("s"),
                command,
                dir.path().to_path_buf(),
                60,
                None,
            )
            .unwrap();
        // The process started, and the job is there, but its id was not returned yet.
        let start = Instant::now();
        while std::fs::read_to_string(&pid_file)
            .unwrap_or_default()
            .is_empty()
        {
            assert!(start.elapsed() < Duration::from_secs(10), "no pid");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let pid = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .to_string();
        let listed = jobs.list(SessionId::new("s")).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].state, JobState::Running);

        drop(started);
        until_dead(&pid).await;
        assert!(jobs.list(SessionId::new("s")).await.unwrap().is_empty());
    }
}
