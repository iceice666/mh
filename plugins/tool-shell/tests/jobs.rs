//! The background commands of `tool-shell`: their lifecycle, limits, output and
//! cleanup. The first tests are the lifecycle checks of A1 of `plans/execution.md`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use contract_session::{AgentId, SessionId, Timestamp, ToolCallId, TurnId};
use contract_tools::{
    CallError, Effect, JobEnd, JobId, JobInfo, JobState, JobsItem, Policy, ProgressSink,
    RegisterError, SessionDeleted, ShellJobs, ShellLaunch, ShellWrapper, ToolCall, ToolCx, ToolDef,
    ToolFilter, ToolInfo, ToolOutput, ToolRegistry,
};
use mh_core::{CancellationToken, Context, Intercept, Manifest, Plugin, Runtime, async_trait};
use serde_json::{Value, json};
use tool_shell::ToolShell;

#[derive(Clone, Default)]
struct Registry(Arc<Mutex<HashMap<String, Arc<ToolDef>>>>);

#[async_trait]
impl ToolRegistry for Registry {
    fn register(&self, _: &Context, tool: ToolDef) -> Result<(), RegisterError> {
        let name = tool.name.clone();
        self.0.lock().unwrap().insert(name, Arc::new(tool));
        Ok(())
    }

    fn list(&self, _: &ToolFilter) -> Vec<ToolInfo> {
        unreachable!()
    }

    async fn call(&self, _: ToolCall, _: ToolCx) -> Result<ToolOutput, CallError> {
        unreachable!()
    }
}

#[async_trait]
impl Plugin for Registry {
    fn manifest(&self) -> Manifest {
        Manifest::new("registry").provides::<dyn ToolRegistry>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        ctx.provide::<dyn ToolRegistry>(Arc::new(self.clone()))?;
        Ok(())
    }
}

struct Launcher(&'static str, &'static [&'static str]);

#[async_trait]
impl Plugin for Launcher {
    fn manifest(&self) -> Manifest {
        Manifest::new("launcher")
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let Self(program, args) = *self;
        ctx.on::<ShellLaunch>(move |mut launch: ShellLaunch| async move {
            launch.wrapper = Some(ShellWrapper {
                program: program.into(),
                args: args.iter().map(Into::into).collect(),
            });
            Ok(Intercept::Continue(launch))
        })?;
        Ok(())
    }
}

#[derive(Clone)]
struct Captured {
    ctx: Context,
    jobs: Arc<dyn ShellJobs>,
}

#[derive(Clone)]
struct Probe(Arc<Mutex<Option<Captured>>>);

#[async_trait]
impl Plugin for Probe {
    fn manifest(&self) -> Manifest {
        Manifest::new("probe")
            .requires::<dyn ShellJobs>()
            .requires::<dyn ToolRegistry>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let jobs = ctx.require::<dyn ShellJobs>()?;
        *self.0.lock().unwrap() = Some(Captured { ctx, jobs });
        Ok(())
    }
}

struct Sh {
    dir: tempfile::TempDir,
    runtime: Runtime,
    registry: Registry,
    ctx: Context,
    jobs: Arc<dyn ShellJobs>,
}

async fn shell(background: bool) -> Sh {
    shell_with(background, None, None, Vec::new()).await
}

async fn shell_with(
    background: bool,
    data_dir: Option<std::path::PathBuf>,
    launcher: Option<Launcher>,
    more: Vec<Arc<dyn Plugin>>,
) -> Sh {
    let registry = Registry::default();
    let probe = Arc::new(Mutex::new(None));
    let runtime = Runtime::new();
    runtime.add(Arc::new(registry.clone())).unwrap();
    let shell = match data_dir {
        Some(dir) => ToolShell::new(dir),
        None => ToolShell::default(),
    }
    .with_background(background);
    runtime.add(Arc::new(shell)).unwrap();
    if let Some(launcher) = launcher {
        runtime.add(Arc::new(launcher)).unwrap();
    }
    for plugin in more {
        runtime.add(plugin).unwrap();
    }
    runtime.add(Arc::new(Probe(probe.clone()))).unwrap();
    runtime.start().await.unwrap();
    let captured = probe.lock().unwrap().take().expect("the probe ran");
    Sh {
        dir: tempfile::tempdir().unwrap(),
        runtime,
        registry,
        ctx: captured.ctx,
        jobs: captured.jobs,
    }
}

impl Sh {
    fn tool(&self, name: &str) -> Arc<ToolDef> {
        self.registry
            .0
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("there is no tool {name}"))
    }

    fn cx(&self, session: &str, cancel: CancellationToken) -> ToolCx {
        ToolCx {
            session: SessionId::new(session),
            agent: AgentId::new("a"),
            turn: TurnId::new("t"),
            cwd: self.dir.path().canonicalize().unwrap(),
            allowed: ToolFilter::All,
            cancel,
            progress: ProgressSink::new(|_| {}),
            parent: None,
            policy: Policy::default(),
        }
    }

    async fn call(&self, session: &str, name: &str, arguments: Value) -> ToolOutput {
        let tool = self.tool(name);
        let call = ToolCall {
            id: ToolCallId::new("c"),
            name: name.to_string(),
            arguments,
        };
        tool.run
            .call((call, self.cx(session, CancellationToken::new())))
            .await
            .unwrap()
    }

    /// Starts a command with the tool and returns its job id.
    async fn start(&self, session: &str, command: &str, timeout: Option<u64>) -> JobId {
        let mut arguments = json!({"command": command});
        if let Some(timeout) = timeout {
            arguments["timeout"] = json!(timeout);
        }
        let output = self.call(session, "shell_start", arguments).await;
        assert!(!output.is_error, "start failed: {}", output.content);
        let id = output
            .content
            .strip_prefix("job ")
            .and_then(|rest| rest.split_once(':'))
            .map(|(id, _)| id.to_string())
            .unwrap_or_else(|| panic!("no job id in {:?}", output.content));
        JobId::new(id)
    }

    async fn info(&self, session: &str, id: &JobId) -> JobInfo {
        self.jobs
            .list(SessionId::new(session))
            .await
            .unwrap()
            .into_iter()
            .find(|job| job.id == *id)
            .expect("the job is kept")
    }

    async fn until_ended(&self, session: &str, id: &JobId) -> JobInfo {
        let start = Instant::now();
        loop {
            let info = self.info(session, id).await;
            if info.state == JobState::Ended {
                return info;
            }
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "the job still runs"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn until_output(&self, session: &str, id: &JobId, part: &str) -> (String, u64) {
        let start = Instant::now();
        loop {
            let read = self
                .jobs
                .read(SessionId::new(session), id.clone(), 0)
                .await
                .unwrap();
            let all = read.text;
            if all.contains(part) {
                return (all, read.next);
            }
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "no {part:?} in {all:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

fn pid_file(dir: &Path) -> std::path::PathBuf {
    dir.join("pid")
}

async fn wait_pid(dir: &Path) -> String {
    let start = Instant::now();
    loop {
        let text = std::fs::read_to_string(pid_file(dir)).unwrap_or_default();
        if !text.trim().is_empty() {
            return text.trim().to_string();
        }
        assert!(start.elapsed() < Duration::from_secs(10), "no pid file");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn until_dead(pid: &str) {
    let start = Instant::now();
    loop {
        let alive = std::process::Command::new("kill")
            .args(["-0", pid])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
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
async fn a_natural_exit_and_a_stop_leave_one_end() {
    let sh = shell(true).await;
    let session = "s";
    for round in 0..40 {
        // Half of them end by themselves, the other half are stopped while starting.
        let command = if round % 2 == 0 { "exit 1" } else { "true" };
        let id = sh.start(session, command, Some(10)).await;
        let stopped = sh
            .jobs
            .stop(SessionId::new(session), id.clone())
            .await
            .unwrap();
        assert!(stopped.end.is_some());
        let first = stopped.end.clone();
        assert!(
            matches!(
                first.as_ref(),
                Some(JobEnd::ExitCode(1) | JobEnd::Exited | JobEnd::Stopped)
            ),
            "{first:?}"
        );
        // A second stop reports the same end, not a new one.
        let again = sh
            .jobs
            .stop(SessionId::new(session), id.clone())
            .await
            .unwrap();
        assert_eq!(again.end, first);
        assert_eq!(again.ended_at, stopped.ended_at);
        let info = sh.info(session, &id).await;
        assert_eq!(info.end, first);
    }
    sh.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_has_output_pages_and_a_stop() {
    let sh = shell(true).await;
    let session = "s";
    let id = sh
        .start(
            session,
            "i=0; while [ $i -lt 5 ]; do echo line$i; i=$((i+1)); done; sleep 30",
            None,
        )
        .await;
    let (text, next) = sh.until_output(session, &id, "line4").await;
    assert!(text.contains("line0\nline1\n"));
    assert_eq!(next, text.len() as u64);
    let info = sh.info(session, &id).await;
    assert_eq!(info.state, JobState::Running);
    assert_eq!(info.timeout, contract_tools::DEFAULT_JOB_TIMEOUT);
    assert_eq!(info.cwd, sh.dir.path().canonicalize().unwrap());

    let stopped = sh
        .jobs
        .stop(SessionId::new(session), id.clone())
        .await
        .unwrap();
    assert_eq!(stopped.end, Some(JobEnd::Stopped));
    // Reading on from the cursor says how it ended.
    let read = sh
        .jobs
        .read(SessionId::new(session), id.clone(), next)
        .await
        .unwrap();
    assert_eq!(read.state, JobState::Ended);
    assert_eq!(read.end, Some(JobEnd::Stopped));
    assert!(!read.more);
    // Stopping again gives the same state.
    let again = sh
        .jobs
        .stop(SessionId::new(session), id.clone())
        .await
        .unwrap();
    assert_eq!(again, stopped);
    // The tool output gives the cursor and the end.
    let read = sh
        .call(session, "shell_read", json!({"id": id.0, "cursor": 0}))
        .await;
    assert!(read.content.contains("line0"), "{}", read.content);
    assert!(read.content.contains("ended: stopped"), "{}", read.content);
    assert!(read.content.contains("next cursor"), "{}", read.content);
    sh.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn another_session_cannot_read_or_stop_the_job() {
    let sh = shell(true).await;
    let id = sh.start("a", "sleep 30", None).await;
    assert!(sh.jobs.list(SessionId::new("b")).await.unwrap().is_empty());
    let read = sh.jobs.read(SessionId::new("b"), id.clone(), 0).await;
    assert_eq!(read, Err(contract_tools::JobError::NotFound));
    let stop = sh.jobs.stop(SessionId::new("b"), id.clone()).await;
    assert_eq!(stop, Err(contract_tools::JobError::NotFound));
    let output = sh.call("b", "shell_read", json!({"id": id.0})).await;
    assert!(output.is_error);
    let output = sh.call("b", "shell_stop", json!({"id": id.0})).await;
    assert!(output.is_error);
    let output = sh
        .call("a", "shell_read", json!({"id": "no-such-job"}))
        .await;
    assert!(output.is_error && output.content.contains("no background command"));
    // The job of a is still running.
    assert_eq!(sh.info("a", &id).await.state, JobState::Running);
    sh.jobs.stop(SessionId::new("a"), id).await.unwrap();
    sh.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_background_tools_are_listed_and_the_limits_hold() {
    let sh = shell(true).await;
    let listed = sh.call("s", "shell_jobs", Value::Null).await;
    assert_eq!(
        listed,
        ToolOutput::ok("No background commands in this session.")
    );
    let mut ids = Vec::new();
    for _ in 0..contract_tools::MAX_JOBS_PER_SESSION {
        ids.push(sh.start("s", "sleep 30", Some(60)).await);
    }
    let refused = sh
        .call("s", "shell_start", json!({"command": "sleep 30"}))
        .await;
    assert!(refused.is_error);
    assert!(
        refused.content.contains("already has 3"),
        "{}",
        refused.content
    );
    // The list shows all three in a form the model can find them by.
    let listed = sh.call("s", "shell_jobs", json!({})).await;
    for id in &ids {
        assert!(listed.content.contains(&id.0), "{}", listed.content);
    }
    assert!(listed.content.contains("sleep 30"));

    // The runtime keeps 12 at the same time, over all sessions.
    let mut more = Vec::new();
    for session in ["b", "c", "d"] {
        for _ in 0..3 {
            more.push((session, sh.start(session, "sleep 30", None).await));
        }
    }
    let refused = sh
        .call("e", "shell_start", json!({"command": "sleep 30"}))
        .await;
    assert!(refused.is_error);
    assert!(
        refused.content.contains("already 12"),
        "{}",
        refused.content
    );

    // One that ends gives its place back.
    sh.jobs
        .stop(SessionId::new("s"), ids[0].clone())
        .await
        .unwrap();
    let next = sh.start("s", "sleep 30", None).await;
    assert_eq!(sh.info("s", &next).await.state, JobState::Running);

    for (session, id) in more {
        let _ = sh.jobs.stop(SessionId::new(session), id).await.unwrap();
    }
    let _ = sh.jobs.stop(SessionId::new("s"), next).await.unwrap();
    let _ = sh
        .jobs
        .stop(SessionId::new("s"), ids[1].clone())
        .await
        .unwrap();
    let _ = sh
        .jobs
        .stop(SessionId::new("s"), ids[2].clone())
        .await
        .unwrap();
    sh.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_failure_does_not_take_a_place() {
    let sh = shell_with(
        true,
        None,
        Some(Launcher("/nonexistent/mh-shell", &[])),
        Vec::new(),
    )
    .await;
    let failed = sh
        .call("s", "shell_start", json!({"command": "echo hi"}))
        .await;
    assert!(failed.is_error, "{}", failed.content);
    assert!(
        failed.content.contains("could not start"),
        "{}",
        failed.content
    );
    let id = failed
        .content
        .strip_prefix("job ")
        .and_then(|rest| rest.split_once(':'))
        .map(|(id, _)| id.to_string())
        .expect("the failed start has a job id");
    let info = sh.info("s", &JobId::new(id)).await;
    assert_eq!(info.state, JobState::Ended);
    assert!(
        matches!(info.end, Some(JobEnd::StartFailed(_))),
        "{:?}",
        info.end
    );

    // With the bad launcher gone, three commands still fit in this session.
    sh.runtime.disable("launcher").await.unwrap();
    let mut ids = Vec::new();
    for _ in 0..3 {
        ids.push(sh.start("s", "sleep 30", None).await);
    }
    let refused = sh
        .call("s", "shell_start", json!({"command": "sleep 30"}))
        .await;
    assert!(refused.is_error);
    for id in ids {
        let _ = sh.jobs.stop(SessionId::new("s"), id).await.unwrap();
    }
    sh.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_kept_output_is_the_last_megabyte_and_a_read_is_32_kib() {
    let sh = shell(true).await;
    let session = "s";
    let id = sh
        .start(session, "head -c 2000000 /dev/zero | tr '\\0' x", Some(60))
        .await;
    let info = sh.until_ended(session, &id).await;
    assert_eq!(info.end, Some(JobEnd::Exited));
    assert_eq!(info.output, 2_000_000);
    assert_eq!(
        info.dropped,
        2_000_000 - contract_tools::MAX_JOB_OUTPUT as u64
    );
    let read = sh
        .jobs
        .read(SessionId::new(session), id.clone(), 0)
        .await
        .unwrap();
    assert_eq!(read.dropped, info.dropped);
    assert!(read.text.len() <= contract_tools::MAX_JOB_READ);
    assert!(read.next - read.dropped <= contract_tools::MAX_JOB_READ as u64);
    assert!(read.more);
    assert!(read.text.bytes().all(|b| b == b'x'));
    // Page through to the end.
    let mut cursor = read.next;
    let mut bytes = read.text.len() as u64;
    while cursor < info.output {
        let page = sh
            .jobs
            .read(SessionId::new(session), id.clone(), cursor)
            .await
            .unwrap();
        bytes += page.text.len() as u64;
        cursor = page.next;
        assert!(page.text.len() <= contract_tools::MAX_JOB_READ);
    }
    let kept = contract_tools::MAX_JOB_OUTPUT as u64 - 1;
    // The last read can be shorter, and the bytes of the kept part are all there.
    assert!(bytes <= contract_tools::MAX_JOB_OUTPUT as u64);
    assert!(bytes >= kept - 4, "{bytes} {kept}");
    let tool_read = sh
        .call(session, "shell_read", json!({"id": id.0, "cursor": 0}))
        .await;
    assert!(
        tool_read
            .content
            .contains("bytes before this point were dropped")
    );
    assert!(tool_read.content.contains("ended: exit 0"));
    sh.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_deadline_stops_the_command() {
    let sh = shell(true).await;
    let session = "s";
    let start = Instant::now();
    let id = sh.start(session, "echo hi; sleep 30", Some(1)).await;
    let info = sh.until_ended(session, &id).await;
    assert_eq!(info.end, Some(JobEnd::TimedOut));
    assert!(start.elapsed() >= Duration::from_millis(900));
    assert!(start.elapsed() < Duration::from_secs(10));
    let read = sh
        .jobs
        .read(SessionId::new(session), id.clone(), 0)
        .await
        .unwrap();
    assert!(read.text.contains("hi"));
    assert_eq!(read.end, Some(JobEnd::TimedOut));
    sh.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_session_stops_its_jobs_and_removes_them() {
    let sh = shell(true).await;
    let dir = sh.dir.path().to_path_buf();
    let _id = sh
        .start(
            "s",
            &format!("echo $$ > {}; sleep 30", pid_file(&dir).display()),
            None,
        )
        .await;
    let pid = wait_pid(&dir).await;
    let other = sh.start("other", "sleep 30", None).await;
    sh.ctx
        .emit(SessionDeleted {
            session: SessionId::new("s"),
        })
        .await;
    until_dead(&pid).await;
    assert!(sh.jobs.list(SessionId::new("s")).await.unwrap().is_empty());
    assert_eq!(sh.info("other", &other).await.state, JobState::Running);
    sh.jobs.stop(SessionId::new("other"), other).await.unwrap();
    sh.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unloading_the_plugin_stops_and_waits_for_the_jobs() {
    let sh = shell(true).await;
    let dir = sh.dir.path().to_path_buf();
    let id = sh
        .start(
            "s",
            &format!("echo $$ > {}; sleep 30", pid_file(&dir).display()),
            None,
        )
        .await;
    let pid = wait_pid(&dir).await;
    // Keep the service alive so that the state after the unload can be read.
    let jobs = sh.jobs.clone();
    sh.runtime.disable("tool-shell").await.unwrap();
    until_dead(&pid).await;
    let info = sh.info("s", &id).await;
    assert_eq!(info.state, JobState::Ended);
    assert_eq!(info.end, Some(JobEnd::Interrupted));
    let listed: Vec<JobInfo> = jobs.list(SessionId::new("s")).await.unwrap();
    assert_eq!(listed.len(), 1);
    sh.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_marks_what_was_running_unknown() {
    let data = tempfile::tempdir().unwrap();
    let saved = vec![
        JobInfo {
            id: JobId::new("old-running"),
            session: SessionId::new("s"),
            command: "sleep 30".into(),
            cwd: "/tmp".into(),
            state: JobState::Running,
            end: None,
            started_at: Timestamp(1),
            ended_at: None,
            timeout: 60,
            output: 12,
            dropped: 0,
        },
        JobInfo {
            id: JobId::new("old-done"),
            session: SessionId::new("s"),
            command: "true".into(),
            cwd: "/tmp".into(),
            state: JobState::Ended,
            end: Some(JobEnd::Exited),
            started_at: Timestamp(2),
            ended_at: Some(Timestamp(3)),
            timeout: 60,
            output: 0,
            dropped: 0,
        },
    ];
    let path = data.path().join("shell-jobs.json");
    std::fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("pgid") && !text.contains("\"pid\""));

    let sh = shell_with(true, Some(data.path().to_path_buf()), None, Vec::new()).await;
    let listed = sh.jobs.list(SessionId::new("s")).await.unwrap();
    assert_eq!(listed.len(), 2);
    let unknown = listed
        .iter()
        .find(|job| job.id == JobId::new("old-running"))
        .unwrap();
    assert_eq!(unknown.state, JobState::Ended);
    assert_eq!(unknown.end, Some(JobEnd::Unknown));
    assert_eq!(unknown.output, 0);
    let done = listed
        .iter()
        .find(|job| job.id == JobId::new("old-done"))
        .unwrap();
    assert_eq!(done.end, Some(JobEnd::Exited));
    // A job of before is never adopted: a stop says it ended, not that it killed it.
    let stopped = sh
        .jobs
        .stop(SessionId::new("s"), JobId::new("old-running"))
        .await
        .unwrap();
    assert_eq!(stopped.end, Some(JobEnd::Unknown));
    sh.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_launcher_and_the_cwd_are_the_same_for_shell_and_shell_start() {
    let sh = shell_with(
        true,
        None,
        Some(Launcher("/usr/bin/env", &["MH_BG_TEST=ready"])),
        Vec::new(),
    )
    .await;
    let dir = sh.dir.path().canonicalize().unwrap();
    let name = dir.file_name().unwrap().to_string_lossy().to_string();
    let foreground = sh
        .call(
            "s",
            "shell",
            json!({"command": "printf '%s:%s' \"$MH_BG_TEST\" \"${PWD##*/}\""}),
        )
        .await;
    assert_eq!(foreground, ToolOutput::ok(format!("ready:{name}")));
    let id = sh
        .start(
            "s",
            "printf '%s:%s' \"$MH_BG_TEST\" \"${PWD##*/}\"; sleep 30",
            None,
        )
        .await;
    let (text, _) = sh.until_output("s", &id, &format!("ready:{name}")).await;
    assert_eq!(text, format!("ready:{name}"));
    sh.jobs.stop(SessionId::new("s"), id).await.unwrap();
    sh.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_watch_starts_with_a_snapshot_and_then_changes() {
    use futures_util::StreamExt as _;
    let sh = shell(true).await;
    let session = SessionId::new("s");
    let mut watch = sh.jobs.watch(session.clone()).await.unwrap();
    assert_eq!(watch.next().await, Some(JobsItem::Snapshot(Vec::new())));
    let id = sh.start("s", "sleep 30", None).await;
    let changed = tokio::time::timeout(Duration::from_secs(10), watch.next())
        .await
        .unwrap()
        .unwrap();
    match changed {
        JobsItem::Changed(info) => {
            assert_eq!(info.id, id);
            assert_eq!(info.state, JobState::Running);
        }
        other => panic!("unexpected {other:?}"),
    }
    sh.jobs.stop(session.clone(), id.clone()).await.unwrap();
    let mut ended = None;
    for _ in 0..4 {
        let next = tokio::time::timeout(Duration::from_secs(10), watch.next())
            .await
            .unwrap();
        if let Some(JobsItem::Changed(info)) = next
            && info.id == id
            && info.state == JobState::Ended
        {
            ended = Some(info);
            break;
        }
    }
    let ended = ended.expect("the end of the job");
    assert_eq!(ended.end, Some(JobEnd::Stopped));
    sh.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn without_the_setting_there_are_no_background_tools() {
    let sh = shell(false).await;
    let names: Vec<String> = sh.registry.0.lock().unwrap().keys().cloned().collect();
    assert_eq!(names, ["shell"]);
    assert!(sh.jobs.list(SessionId::new("s")).await.unwrap().is_empty());
    // The service still answers, so the window can tell that there are none.
    let mut watch = sh.jobs.watch(SessionId::new("s")).await.unwrap();
    use futures_util::StreamExt as _;
    assert_eq!(watch.next().await, Some(JobsItem::Snapshot(Vec::new())));
    sh.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_four_tools_have_the_expected_effects() {
    let sh = shell(true).await;
    let effect = |name: &str| sh.tool(name).effect;
    assert_eq!(effect("shell"), Effect::Any);
    assert_eq!(effect("shell_start"), Effect::Any);
    assert_eq!(effect("shell_stop"), Effect::Any);
    assert_eq!(effect("shell_jobs"), Effect::None);
    assert_eq!(effect("shell_read"), Effect::None);
    sh.runtime.shutdown().await;
}
