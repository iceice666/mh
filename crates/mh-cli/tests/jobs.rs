//! The background commands of `tool-shell`, through the agent loop: the acceptance
//! checks of A1 and A2 of `plans/execution.md`.

mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{App, FakeLlm, Step, app, find, soon, text};
use contract_agent::{
    Answer, EventStream, Prompted, RequestKey, SessionEvent, SessionId, SessionItem, SessionState,
    TurnOutcome, WhenBusy,
};
use contract_llm::Block;
use contract_tools::{Effect, ToolCall, ToolRegistry};
use futures_util::StreamExt as _;
use mh_cli::{BUILT_IN_PROFILES, Host, Table, build, launch};
use mh_core::{Context, Manifest, Plugin, Runtime};
use mh_profile::{Paths, Profiles};
use serde_json::json;
use tokio::sync::mpsc;

fn plugins(dir: &Path) -> Vec<Arc<dyn Plugin>> {
    vec![
        Arc::new(approval_default::ApprovalDefault),
        Arc::new(tool_shell::ToolShell::new(dir.join("mh/data")).with_background(true)),
    ]
}

fn call(id: &str, name: &str, arguments: serde_json::Value) -> Block {
    common::call(id, name, arguments)
}

async fn events_after_snapshot(a: &App, session: &SessionId) -> EventStream {
    let mut events = a.agent.subscribe(session.clone(), None).await.unwrap();
    soon(async {
        loop {
            if let Some(SessionItem::Snapshot(_)) = events.next().await {
                return;
            }
        }
    })
    .await;
    events
}

/// Runs a turn, answering each request with `answer`. Returns the outcome and the calls
/// that asked.
async fn run_turn(
    a: &App,
    session: &SessionId,
    prompt: &str,
    answer: Option<Answer>,
) -> (TurnOutcome, Vec<ToolCall>) {
    let mut events = events_after_snapshot(a, session).await;
    let turn = a
        .agent
        .prompt(
            session.clone(),
            contract_agent::UserInput::new(prompt),
            RequestKey(prompt.to_string()),
            WhenBusy::Reject,
        )
        .await
        .unwrap();
    let Prompted::Turn(turn) = turn else {
        panic!("a turn did not start");
    };
    let mut asked = Vec::new();
    let outcome = soon(async {
        loop {
            let SessionItem::Durable { event, .. } = events.next().await.unwrap() else {
                continue;
            };
            match event {
                SessionEvent::ApprovalRequested { approval, call, .. } => {
                    asked.push(call);
                    let answer = answer.clone().unwrap_or_else(Answer::approve);
                    a.agent
                        .respond(session.clone(), approval, answer)
                        .await
                        .unwrap();
                }
                SessionEvent::TurnEnded {
                    turn: ended,
                    outcome,
                    ..
                } if ended == turn => return outcome,
                _ => {}
            }
        }
    })
    .await;
    (outcome, asked)
}

fn results(log: &[SessionEvent]) -> Vec<String> {
    log.iter()
        .filter_map(|event| match event {
            SessionEvent::ToolResult { output, .. } => Some(output.content.clone()),
            _ => None,
        })
        .collect()
}

fn job_id(result: &str) -> String {
    result
        .strip_prefix("job ")
        .and_then(|rest| rest.split_once(':'))
        .map(|(id, _)| id.to_string())
        .unwrap_or_else(|| panic!("no job id in {result:?}"))
}

/// A small TCP server, to see whether it still holds its port.
fn server_script(port: u16) -> String {
    format!(
        "import socket, time\n\
         s = socket.socket()\n\
         s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)\n\
         s.bind(('127.0.0.1', {port}))\n\
         s.listen()\n\
         print('ready', flush=True)\n\
         while True:\n\
         \x20   time.sleep(1)\n"
    )
}

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

async fn port_open(port: u16) -> bool {
    tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .is_ok()
}

async fn until_port(port: u16, open: bool) {
    let start = Instant::now();
    loop {
        if port_open(port).await == open {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "port {port} is {}",
            if open { "still closed" } else { "still open" }
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn state(a: &App, session: &SessionId) -> SessionState {
    let page = a.agent.list_sessions(None, 50).await.unwrap();
    page.sessions
        .into_iter()
        .find(|info| info.id == *session)
        .map(|info| info.state)
        .unwrap_or(SessionState::Idle)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_starts_and_is_found_read_and_stopped_across_turns() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let port = free_port();
    std::fs::write(work.join("server.py"), server_script(port)).unwrap();
    let llm = FakeLlm::default();
    llm.push([
        // Turn 1: start it. It needs an approval.
        Step::Reply(vec![call(
            "start",
            "shell_start",
            json!({"command": "python3 -u server.py", "timeout": 60}),
        )]),
        Step::Reply(vec![text("Started.")]),
    ]);
    let a = app(dir.path(), llm.clone(), plugins(dir.path())).await;
    let session = a.session("s").await;

    let (outcome, asked) = run_turn(&a, &session, "Start the server", None).await;
    assert_eq!(outcome, TurnOutcome::Completed);
    assert_eq!(asked.len(), 1, "the start needs an approval");
    assert_eq!(asked[0].name, "shell_start");
    let log = a.log(&session).await;
    let started = results(&log).remove(0);
    let id = job_id(&started);
    assert!(started.contains("running"), "{started}");
    until_port(port, true).await;
    // The agent is idle while the command runs.
    assert_eq!(state(&a, &session).await, SessionState::Idle);
    let requests = llm.requests.lock().unwrap().len();

    // Turn 2: the list finds it again.
    llm.push([
        Step::Reply(vec![call("jobs", "shell_jobs", json!({}))]),
        Step::Reply(vec![text("It is there.")]),
    ]);
    let (outcome, asked) = run_turn(&a, &session, "Which commands run?", None).await;
    assert_eq!(outcome, TurnOutcome::Completed);
    assert!(asked.is_empty(), "the list needs no approval");
    let log = a.log(&session).await;
    let listed = results(&log).pop().unwrap();
    assert!(listed.contains(&id), "{listed}");
    assert!(listed.contains("running"), "{listed}");
    assert!(listed.contains("python3 -u server.py"), "{listed}");
    assert_eq!(llm.requests.lock().unwrap().len(), requests + 2);

    // Turn 3: read the output from its first byte.
    llm.push([
        Step::Reply(vec![call(
            "read",
            "shell_read",
            json!({"id": id, "cursor": 0}),
        )]),
        Step::Reply(vec![text("It said ready.")]),
    ]);
    let (outcome, asked) = run_turn(&a, &session, "What did it print?", None).await;
    assert_eq!(outcome, TurnOutcome::Completed);
    assert!(asked.is_empty(), "reading needs no approval");
    let log = a.log(&session).await;
    let read = results(&log).pop().unwrap();
    assert!(read.contains("ready"), "{read}");
    assert!(read.contains("running"), "{read}");
    assert!(read.contains("next cursor"), "{read}");

    // Turn 4: stop it. The model needs an approval for that too.
    llm.push([
        Step::Reply(vec![call("stop", "shell_stop", json!({"id": id}))]),
        Step::Reply(vec![text("Stopped.")]),
    ]);
    let (outcome, asked) = run_turn(&a, &session, "Stop it", None).await;
    assert_eq!(outcome, TurnOutcome::Completed);
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].name, "shell_stop");
    let log = a.log(&session).await;
    let stopped = results(&log).pop().unwrap();
    assert!(stopped.contains("ended: stopped"), "{stopped}");
    until_port(port, false).await;
    assert_eq!(state(&a, &session).await, SessionState::Idle);
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rejected_start_leaves_no_command() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let port = free_port();
    std::fs::write(work.join("server.py"), server_script(port)).unwrap();
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![call(
            "start",
            "shell_start",
            json!({"command": "python3 -u server.py"}),
        )]),
        Step::Reply(vec![call("jobs", "shell_jobs", json!({}))]),
        Step::Reply(vec![text("Fine.")]),
    ]);
    let a = app(dir.path(), llm.clone(), plugins(dir.path())).await;
    let session = a.session("s").await;
    let answer = Answer::Reject {
        note: Some("not now".into()),
    };
    let (outcome, asked) = run_turn(&a, &session, "Start it", Some(answer)).await;
    assert_eq!(outcome, TurnOutcome::Completed);
    assert_eq!(asked.len(), 1);
    let log = a.log(&session).await;
    let results = results(&log);
    assert!(
        results[0].contains("did not approve") && results[0].contains("not now"),
        "{:?}",
        results[0]
    );
    assert_eq!(results[1], "No background commands in this session.");
    assert!(!port_open(port).await);
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_belongs_to_its_session_and_not_to_a_fork() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let port = free_port();
    std::fs::write(work.join("server.py"), server_script(port)).unwrap();
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![call(
            "start",
            "shell_start",
            json!({"command": "python3 -u server.py", "timeout": 60}),
        )]),
        Step::Reply(vec![text("Started.")]),
    ]);
    let a = app(dir.path(), llm.clone(), plugins(dir.path())).await;
    let session = a.session("s").await;
    let (outcome, _) = run_turn(&a, &session, "Start it", None).await;
    assert_eq!(outcome, TurnOutcome::Completed);
    let log = a.log(&session).await;
    let id = job_id(&results(&log).remove(0));
    until_port(port, true).await;

    // Another session does not own the job.
    let other = a.session("other").await;
    llm.push([
        Step::Reply(vec![
            call("read", "shell_read", json!({"id": id})),
            call("stop", "shell_stop", json!({"id": id})),
        ]),
        Step::Reply(vec![text("It is not mine.")]),
    ]);
    let (outcome, _) = run_turn(&a, &other, "Read it", None).await;
    assert_eq!(outcome, TurnOutcome::Completed);
    let other_results = results(&a.log(&other).await);
    assert!(
        other_results
            .iter()
            .all(|result| result.contains("no background command")),
        "{other_results:?}"
    );
    assert!(port_open(port).await, "another session stopped it");

    // A fork has new ownership too.
    let page = a.agent.list_sessions(None, 50).await.unwrap();
    let seq = page
        .sessions
        .iter()
        .find(|info| info.id == session)
        .unwrap()
        .last_seq;
    let fork = a
        .agent
        .fork_session(session.clone(), seq, RequestKey("fork".into()))
        .await
        .unwrap();
    llm.push([
        Step::Reply(vec![call("read", "shell_read", json!({"id": id}))]),
        Step::Reply(vec![text("Not mine either.")]),
    ]);
    let (outcome, _) = run_turn(&a, &fork, "Read it", None).await;
    assert_eq!(outcome, TurnOutcome::Completed);
    let fork_results = results(&a.log(&fork).await);
    assert!(
        fork_results
            .last()
            .unwrap()
            .contains("no background command"),
        "{fork_results:?}"
    );

    // The owner can still stop it, and deleting the session cleans it up.
    a.agent.delete_session(session.clone()).await.unwrap();
    until_port(port, false).await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_a_turn_keeps_a_job_and_deleting_the_session_stops_it() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let port = free_port();
    std::fs::write(work.join("server.py"), server_script(port)).unwrap();
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![call(
            "start",
            "shell_start",
            json!({"command": "python3 -u server.py", "timeout": 60}),
        )]),
        Step::Reply(vec![text("Started.")]),
    ]);
    let a = app(dir.path(), llm.clone(), plugins(dir.path())).await;
    let session = a.session("s").await;
    let (outcome, _) = run_turn(&a, &session, "Start it", None).await;
    assert_eq!(outcome, TurnOutcome::Completed);
    until_port(port, true).await;

    // A turn of the same session is cancelled: the command goes on.
    llm.push([Step::Hang("thinking")]);
    let mut events = events_after_snapshot(&a, &session).await;
    let turn = a
        .agent
        .prompt(
            session.clone(),
            contract_agent::UserInput::new("wait"),
            RequestKey("wait".into()),
            WhenBusy::Reject,
        )
        .await
        .unwrap();
    let Prompted::Turn(turn) = turn else {
        panic!("no turn");
    };
    find(&mut events, |item| match item {
        SessionItem::Live(_) => Some(()),
        _ => None,
    })
    .await;
    a.agent.cancel(turn.clone()).await.unwrap();
    assert!(matches!(
        a.ended(&session, &turn).await,
        TurnOutcome::Cancelled { .. }
    ));
    assert!(port_open(port).await, "cancelling the turn stopped the job");

    // Deleting the session stops it and waits until the port is free.
    a.agent.delete_session(session.clone()).await.unwrap();
    until_port(port, false).await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_that_ends_by_itself_starts_no_new_turn() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![call(
            "start",
            "shell_start",
            json!({"command": "echo done; sleep 30", "timeout": 1}),
        )]),
        Step::Reply(vec![text("Started.")]),
    ]);
    let a = app(dir.path(), llm.clone(), plugins(dir.path())).await;
    let session = a.session("s").await;
    let (outcome, _) = run_turn(&a, &session, "Start it", None).await;
    assert_eq!(outcome, TurnOutcome::Completed);
    let requests = llm.requests.lock().unwrap().len();
    // Wait for the deadline. Nothing asks the model again.
    tokio::time::sleep(Duration::from_millis(1300)).await;
    assert_eq!(llm.requests.lock().unwrap().len(), requests);
    assert_eq!(state(&a, &session).await, SessionState::Idle);
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_direnv_launcher_wraps_foreground_and_background_alike() {
    let has_direnv = std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join("direnv").is_file()));
    if !has_direnv {
        eprintln!("skipping: direnv is not installed");
        return;
    }
    // direnv does not promise to set DIRENV_IN_ENVRC in the launched shell.
    // Give this test a private approval database and verify an actual export.
    // A child process keeps the environment changes out of concurrent tests.
    if std::env::var_os("MH_TEST_DIRENV_CHILD").is_none() {
        let home = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "the_direnv_launcher_wraps_foreground_and_background_alike",
            ])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", home.path())
            .env("TMPDIR", home.path())
            .env("XDG_CONFIG_HOME", home.path().join("config"))
            .env("XDG_DATA_HOME", home.path().join("data"))
            .env("DIRENV_LOG_FORMAT", "")
            .env("MH_TEST_DIRENV_CHILD", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let mut more = plugins(dir.path());
    more.push(Arc::new(workspace_direnv::WorkspaceDirenv));
    let a = app(dir.path(), llm.clone(), more).await;
    let work = dir.path().join("work");
    std::fs::write(work.join(".envrc"), "export MH_TEST_WRAPPED=1\n").unwrap();
    let allow = std::process::Command::new("direnv")
        .arg("allow")
        .current_dir(&work)
        .output()
        .unwrap();
    assert!(allow.status.success(), "{allow:?}");
    let session = a.session("s").await;

    // Turn 1: the foreground command goes through the same launcher.
    llm.push([
        Step::Reply(vec![call(
            "fg",
            "shell",
            json!({"command": "printf '%s:%s' \"${MH_TEST_WRAPPED:-none}\" \"${PWD##*/}\""}),
        )]),
        Step::Reply(vec![text("Ran.")]),
    ]);
    let (outcome, _) = run_turn(&a, &session, "Run it", None).await;
    assert_eq!(outcome, TurnOutcome::Completed);
    let fg = results(&a.log(&session).await).remove(0);
    assert_eq!(fg, "1:work", "direnv did not wrap the foreground command");

    // Turn 2: the background command.
    llm.push([
        Step::Reply(vec![call(
            "bg",
            "shell_start",
            json!({"command": "printf '%s:%s' \"${MH_TEST_WRAPPED:-none}\" \"${PWD##*/}\"; sleep 30"}),
        )]),
        Step::Reply(vec![text("Started.")]),
    ]);
    let (outcome, _) = run_turn(&a, &session, "Start it", None).await;
    assert_eq!(outcome, TurnOutcome::Completed);
    let started = results(&a.log(&session).await).pop().unwrap();
    let id = job_id(&started);

    // shell_start can return before direnv has launched the shell.
    let bg = soon(async {
        for attempt in 0.. {
            let read = format!("read-{attempt}");
            llm.push([
                Step::Reply(vec![call(
                    &read,
                    "shell_read",
                    json!({"id": id, "cursor": 0}),
                )]),
                Step::Reply(vec![text("Read.")]),
            ]);
            let (outcome, _) = run_turn(&a, &session, &read, None).await;
            assert_eq!(outcome, TurnOutcome::Completed);
            let output = results(&a.log(&session).await).pop().unwrap();
            if !output.contains("next cursor 0]") {
                return output;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        unreachable!()
    })
    .await;
    assert!(
        bg.starts_with("1:work"),
        "direnv did not wrap the background command: {bg:?}"
    );
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mh_run_offers_no_background_tools() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::under(&dir.path().join("mh"));
    std::fs::create_dir_all(&paths.config).unwrap();
    let text = "[profile]\nplugins = [\"tools-core\", \"tool-shell\"]\n\
                [plugin.tool-shell]\nbackground = true\n";
    std::fs::write(paths.config.join("test.toml"), text).unwrap();
    let tools = async |short_lived: bool| {
        let profiles = Profiles {
            builtin: BUILT_IN_PROFILES,
            dir: paths.config.clone(),
        };
        let profile = profiles.read("test").unwrap();
        let runtime = Runtime::new();
        let host = Host::new(paths.clone(), "/".into(), runtime.clone()).short_lived(short_lived);
        let mut plugins = build(&Table::built_in(), &profile, &host, |_| true).unwrap();
        // A listener that asks for the registry and captures it.
        let (send, mut taken) = mpsc::unbounded_channel::<Arc<dyn ToolRegistry>>();
        let manifest = Manifest::new("probe").requires::<dyn ToolRegistry>();
        plugins.push(common::plugin(manifest, move |ctx: Context| {
            let send = send.clone();
            async move {
                let registry = ctx.require::<dyn ToolRegistry>()?;
                let _ = send.send(registry);
                Ok(())
            }
        }));
        let _runtime = launch(runtime, plugins).await.unwrap();
        let registry = taken.recv().await.unwrap();
        let names: Vec<String> = registry
            .list(&contract_agent::ToolFilter::All)
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        names
    };
    let normal = tools(false).await;
    assert!(normal.contains(&"shell_start".to_string()), "{normal:?}");
    assert!(normal.contains(&"shell_jobs".to_string()));
    assert!(normal.contains(&"shell_read".to_string()));
    assert!(normal.contains(&"shell_stop".to_string()));
    let short = tools(true).await;
    assert_eq!(short, vec!["read_output".to_string(), "shell".to_string()]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_background_tools_are_not_for_explore() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let mut more = plugins(dir.path());
    more.push(Arc::new(tool_task::ToolTask));
    llm.push([
        Step::Reply(vec![call(
            "t",
            "task",
            json!({"agent": "explore", "task": "Look"}),
        )]),
        Step::Reply(vec![call(
            "s",
            "shell_start",
            json!({"command": "sleep 30"}),
        )]),
        Step::Reply(vec![text("No.")]),
        Step::Reply(vec![text("Done.")]),
    ]);
    let a = app(dir.path(), llm.clone(), more).await;
    let session = a.session("s").await;
    let (outcome, _) = run_turn(&a, &session, "Go", None).await;
    assert_eq!(outcome, TurnOutcome::Completed);
    // The child session got the error that the tool does not exist.
    let page = a.agent.list_sessions(None, 50).await.unwrap();
    let child = page
        .sessions
        .into_iter()
        .find(|info| {
            info.parent
                .as_ref()
                .is_some_and(|parent| parent.session == session)
        })
        .unwrap();
    let child_log = a.log(&child.id).await;
    let said = results(&child_log).join("\n");
    assert!(said.contains("no tool `shell_start`"), "{said}");
    assert!(!said.contains("job "));
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_shell_tools_keep_their_effects() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let a = app(dir.path(), llm, plugins(dir.path())).await;
    let tools = a.services.tools.list(&contract_agent::ToolFilter::All);
    let effect = |name: &str| {
        tools
            .iter()
            .find(|tool| tool.name == name)
            .map(|tool| tool.effect)
            .unwrap_or_else(|| panic!("no tool {name}"))
    };
    assert_eq!(effect("shell_start"), Effect::Any);
    assert_eq!(effect("shell_stop"), Effect::Any);
    assert_eq!(effect("shell_jobs"), Effect::None);
    assert_eq!(effect("shell_read"), Effect::None);
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_a_turn_before_the_approval_leaves_no_command() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let port = free_port();
    std::fs::write(work.join("server.py"), server_script(port)).unwrap();
    let llm = FakeLlm::default();
    llm.push([Step::Reply(vec![call(
        "start",
        "shell_start",
        json!({"command": "python3 -u server.py", "timeout": 60}),
    )])]);
    let a = app(dir.path(), llm.clone(), plugins(dir.path())).await;
    let session = a.session("s").await;
    let mut events = events_after_snapshot(&a, &session).await;
    let turned = a
        .agent
        .prompt(
            session.clone(),
            contract_agent::UserInput::new("Start it"),
            RequestKey("start".into()),
            WhenBusy::Reject,
        )
        .await
        .unwrap();
    let Prompted::Turn(turn) = turned else {
        panic!("no turn");
    };
    find(&mut events, |item| match item {
        SessionItem::Durable {
            event: SessionEvent::ApprovalRequested { .. },
            ..
        } => Some(()),
        _ => None,
    })
    .await;
    a.agent.cancel(turn.clone()).await.unwrap();
    assert!(matches!(
        a.ended(&session, &turn).await,
        TurnOutcome::Cancelled { .. }
    ));
    // The next turn asks for the list: the cancelled start left nothing.
    llm.push([
        Step::Reply(vec![call("jobs", "shell_jobs", json!({}))]),
        Step::Reply(vec![text("Nothing.")]),
    ]);
    let (outcome, _) = run_turn(&a, &session, "What runs?", None).await;
    assert_eq!(outcome, TurnOutcome::Completed);
    let log = a.log(&session).await;
    assert_eq!(
        results(&log).last().unwrap(),
        "No background commands in this session."
    );
    assert!(!port_open(port).await);
    a.stop().await;
}
