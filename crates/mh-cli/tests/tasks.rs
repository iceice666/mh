//! The model gives tasks to other agents with `task`.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{App, FakeLlm, Step, app, call, check_log, find, soon, text};
use contract_agent::{
    Answer, SessionEvent, SessionId, SessionInfo, SessionItem, SessionState, SubsessionOutcome,
    TurnOutcome,
};
use mh_core::Plugin;
use serde_json::json;
use tokio::sync::mpsc;

fn plugins() -> Vec<Arc<dyn Plugin>> {
    vec![
        Arc::new(approval_default::ApprovalDefault),
        Arc::new(tool_shell::ToolShell::default()),
        Arc::new(tool_task::ToolTask),
    ]
}

fn task(id: &str, agent: &str, what: &str) -> contract_llm::Block {
    call(id, "task", json!({"agent": agent, "task": what}))
}

/// The sessions below `parent`, when there are `count` of them.
async fn children(a: &App, parent: &SessionId, count: usize) -> Vec<SessionInfo> {
    soon(async {
        loop {
            let page = a.agent.list_sessions(None, 50).await.unwrap();
            let is_below = |info: &SessionInfo| {
                info.parent
                    .as_ref()
                    .is_some_and(|above| above.session == *parent)
            };
            let below: Vec<_> = page.sessions.into_iter().filter(is_below).collect();
            if below.len() == count {
                return below;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
}

async fn state(a: &App, session: &SessionId) -> SessionState {
    let page = a.agent.list_sessions(None, 50).await.unwrap();
    let found = page.sessions.into_iter().find(|info| info.id == *session);
    found.unwrap().state
}

/// The results of the calls in the log, in their order.
fn results(log: &[SessionEvent]) -> Vec<String> {
    let result = |event: &SessionEvent| match event {
        SessionEvent::ToolResult { output, .. } => Some(output.content.clone()),
        _ => None,
    };
    log.iter().filter_map(result).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn two_tasks_run_at_the_same_time() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let (one, first) = mpsc::unbounded_channel();
    let (two, second) = mpsc::unbounded_channel();
    llm.push([
        Step::Reply(vec![
            task("1", "explore", "Find the limit"),
            task("2", "explore", "Find the tests"),
        ]),
        // One for each task, whichever asks first.
        Step::Slow(first),
        Step::Slow(second),
        Step::Reply(vec![text("Both are found.")]),
    ]);
    let a = app(dir.path(), llm.clone(), plugins()).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "Look around").await;

    // Both tasks have a session of their own below this one, and both work.
    let below = children(&a, &session, 2).await;
    soon(async {
        while llm.requests.lock().unwrap().len() < 3 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    for child in &below {
        assert_eq!(state(&a, &child.id).await, SessionState::Running);
        assert_eq!(child.agent.to_string(), "explore");
        // In the directory of the session above, and with its model.
        let parent = a.agent.list_sessions(None, 50).await.unwrap();
        let parent = parent
            .sessions
            .into_iter()
            .find(|info| info.id == session)
            .unwrap();
        assert_eq!((&child.cwd, &child.model), (&parent.cwd, &parent.model));
    }
    // The one that is done first has its result first.
    two.send("The tests are in tests/.".to_string()).unwrap();
    drop(two);
    soon(async {
        while results(&a.log(&session).await).is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    one.send("The limit is 10.".to_string()).unwrap();
    drop(one);
    assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);

    let log = a.log(&session).await;
    check_log(&log);
    assert_eq!(
        results(&log),
        ["The tests are in tests/.", "The limit is 10."]
    );
    let ended = log.iter().filter(|event| {
        let done = SubsessionOutcome::Turn(TurnOutcome::Completed);
        matches!(event, SessionEvent::ChildSessionEnded { outcome, .. } if *outcome == done)
    });
    assert_eq!(ended.count(), 2);
    for child in &below {
        check_log(&a.log(&child.id).await);
        assert_eq!(state(&a, &child.id).await, SessionState::Idle);
    }
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_task_cannot_do() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let write = call("w", "write_file", json!({"path": "a.txt", "content": "x"}));
    llm.push([
        // An agent that only looks cannot write.
        Step::Reply(vec![task("1", "explore", "Change a file")]),
        Step::Reply(vec![write]),
        Step::Reply(vec![text("I could not.")]),
        // A task gives no tasks.
        Step::Reply(vec![task("2", "default", "Ask somebody else")]),
        Step::Reply(vec![task("3", "default", "Do it")]),
        Step::Reply(vec![text("Nobody else can.")]),
        // Nobody has this name, and there is nothing to do.
        Step::Reply(vec![task("4", "nobody", "x"), task("5", "explore", " ")]),
        Step::Reply(vec![text("That is all.")]),
    ]);
    let a = app(dir.path(), llm.clone(), plugins()).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "Try it").await;
    assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);

    let log = a.log(&session).await;
    check_log(&log);
    let results = results(&log);
    assert_eq!(results[..2], ["I could not.", "Nobody else can."]);
    // These two ran at the same time, so either one can be first.
    let rest = &results[2..];
    assert!(
        rest.iter()
            .any(|result| result.contains("`nobody` is not available")),
        "{rest:?}"
    );
    assert!(
        rest.iter().any(|result| result == "the task is empty"),
        "{rest:?}"
    );
    assert!(!dir.path().join("work/a.txt").exists());
    let below = children(&a, &session, 2).await;
    let said: Vec<_> = futures_util::future::join_all(below.iter().map(|child| a.log(&child.id)))
        .await
        .iter()
        .flat_map(|log| self::results(log))
        .collect();
    assert!(
        said.iter()
            .any(|result| result.contains("no tool `write_file`")),
        "{said:?}"
    );
    assert!(
        said.iter()
            .any(|result| result.contains("cannot give tasks")),
        "{said:?}"
    );
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_asks_and_a_task_is_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![task("1", "default", "Run the command")]),
        Step::Reply(vec![call(
            "c",
            "shell",
            json!({"command": "echo ran > out.txt"}),
        )]),
        Step::Reply(vec![text("It ran.")]),
        Step::Reply(vec![task("2", "default", "Wait")]),
        Step::Hang("Waiting"),
    ]);
    let a = app(dir.path(), llm.clone(), plugins()).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "Go").await;

    // The request of the task is in its own session. The session above only runs.
    let child = children(&a, &session, 1).await.remove(0).id;
    let mut events = a.agent.subscribe(child.clone(), None).await.unwrap();
    let approval = find(&mut events, |item| match item {
        SessionItem::Durable {
            event: SessionEvent::ApprovalRequested { approval, .. },
            ..
        } => Some(approval),
        _ => None,
    })
    .await;
    assert_eq!(state(&a, &child).await, SessionState::WaitingApproval);
    assert_eq!(state(&a, &session).await, SessionState::Running);
    a.agent
        .respond(child.clone(), approval, Answer::approve())
        .await
        .unwrap();

    // The second task runs when the user stops the turn. It ends with the turn.
    let second = children(&a, &session, 2).await;
    let second = second.into_iter().find(|info| info.id != child).unwrap().id;
    a.streaming(&second).await;
    assert_eq!(
        std::fs::read_to_string(dir.path().join("work/out.txt")).unwrap(),
        "ran\n"
    );
    a.agent.cancel(turn.clone()).await.unwrap();
    assert!(matches!(
        a.ended(&session, &turn).await,
        TurnOutcome::Cancelled { .. }
    ));

    let log = a.log(&session).await;
    check_log(&log);
    assert_eq!(results(&log)[0], "It ran.");
    let ends = log.iter().filter_map(|event| match event {
        SessionEvent::ChildSessionEnded { outcome, .. } => Some(outcome.clone()),
        _ => None,
    });
    let ends: Vec<_> = ends.collect();
    assert_eq!(ends.len(), 2);
    assert_eq!(ends[0], SubsessionOutcome::Turn(TurnOutcome::Completed));
    assert!(matches!(
        &ends[1],
        SubsessionOutcome::Turn(TurnOutcome::Cancelled { .. })
    ));
    for task in [&child, &second] {
        check_log(&a.log(task).await);
        assert_eq!(state(&a, task).await, SessionState::Idle);
    }
    a.stop().await;
}
