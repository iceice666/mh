//! Plan mode: nothing is changed until the user accepts a plan.

mod common;

use std::sync::Arc;

use common::{FakeLlm, Step, app, call, check_log, find, key, opts, text};
use contract_agent::{
    EventStream, Message, Mode, Question, QuestionId, Reply, SessionEvent, SessionItem,
    SessionOpts, TurnOutcome,
};
use mh_core::Plugin;
use serde_json::json;

fn plugins() -> Vec<Arc<dyn Plugin>> {
    vec![
        Arc::new(approval_default::ApprovalDefault),
        Arc::new(tool_shell::ToolShell),
        Arc::new(tool_plan::ToolPlan),
    ]
}

async fn asked(events: &mut EventStream) -> (QuestionId, Question) {
    find(events, |item| match item {
        SessionItem::Durable {
            event: SessionEvent::QuestionAsked { question, ask, .. },
            ..
        } => Some((question, ask)),
        _ => None,
    })
    .await
}

/// What the model got as results, and whether the request ended with the note about
/// plan mode.
fn last_request(llm: &FakeLlm) -> (Vec<String>, bool) {
    let request = llm.last_request();
    let results = request.messages.iter().filter_map(|message| match message {
        Message::ToolResult { content, .. } => Some(content.clone()),
        _ => None,
    });
    let is_told = matches!(
        request.messages.last(),
        Some(Message::User { text, .. }) if text.contains("The session is in plan mode")
    );
    (results.collect(), is_told)
}

fn write(id: &str, name: &str) -> contract_llm::Block {
    call(id, "write_file", json!({"path": name, "content": "x"}))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_that_the_user_accepts() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![
            write("1", "early.txt"),
            call("2", "shell", json!({"command": "touch sh.txt"})),
        ]),
        Step::Reply(vec![call(
            "3",
            "propose_plan",
            json!({"plan": "1. Write `a.txt`."}),
        )]),
        Step::Reply(vec![write("4", "a.txt")]),
        Step::Reply(vec![text("Done.")]),
    ]);
    let a = app(dir.path(), llm.clone(), plugins()).await;
    let plan = SessionOpts {
        mode: Mode::Plan,
        ..opts()
    };
    let session = a.agent.create_session(plan, key("s")).await.unwrap();
    let mut events = a.agent.subscribe(session.clone(), None).await.unwrap();
    let turn = a.prompt(&session, "Add the file").await;

    // Nothing with an effect runs, and nobody is asked about it. The model reads why.
    let (question, ask) = asked(&mut events).await;
    let (results, is_told) = last_request(&llm);
    assert!(is_told);
    assert_eq!(results.len(), 2);
    assert!(
        results.iter().all(|result| result.contains("plan mode")),
        "{results:?}"
    );
    let work = dir.path().join("work");
    assert!(!work.join("early.txt").exists() && !work.join("sh.txt").exists());
    // The plan is a question with three ways to go on.
    assert!(ask.text.ends_with("1. Write `a.txt`.") && !ask.multiple);
    let labels: Vec<_> = ask
        .options
        .iter()
        .map(|option| option.label.as_str())
        .collect();
    assert_eq!(labels.len(), 3);
    assert!(labels[1].contains("do not ask for changes of files"));

    // The user starts the work without questions about files. The same turn goes on,
    // and the change runs.
    a.agent
        .answer(session.clone(), question, Reply::Options(vec![1]))
        .await
        .unwrap();
    assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);
    assert_eq!(std::fs::read_to_string(work.join("a.txt")).unwrap(), "x");
    let (results, is_told) = last_request(&llm);
    assert!(!is_told, "the model is not told about a mode that is over");
    assert!(results[2].contains("accepted the plan"), "{results:?}");
    let log = a.log(&session).await;
    check_log(&log);
    let modes = log.iter().filter_map(|event| match event {
        SessionEvent::ModeChanged { mode } => Some(*mode),
        _ => None,
    });
    assert_eq!(modes.collect::<Vec<_>>(), [Mode::AcceptEdits]);
    let requests = log
        .iter()
        .filter(|e| matches!(e, SessionEvent::ApprovalRequested { .. }));
    assert_eq!(requests.count(), 0);
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_that_is_not_ready() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![call("1", "propose_plan", json!({"plan": "Do it."}))]),
        Step::Reply(vec![call(
            "2",
            "propose_plan",
            json!({"plan": "Do it well."}),
        )]),
        Step::Reply(vec![write("3", "a.txt")]),
        Step::Reply(vec![call("4", "propose_plan", json!({"plan": " "}))]),
        Step::Reply(vec![text("I wait.")]),
    ]);
    let a = app(dir.path(), llm.clone(), plugins()).await;
    let plan = SessionOpts {
        mode: Mode::Plan,
        ..opts()
    };
    let session = a.agent.create_session(plan, key("s")).await.unwrap();
    let mut events = a.agent.subscribe(session.clone(), None).await.unwrap();
    let turn = a.prompt(&session, "Add the file").await;

    // The user says what is missing, and then wants more planning.
    let (first, _) = asked(&mut events).await;
    let more = Reply::Text("Name the file.".to_string());
    a.agent.answer(session.clone(), first, more).await.unwrap();
    let (second, _) = asked(&mut events).await;
    assert!(last_request(&llm).0[0].ends_with("Name the file."));
    a.agent
        .answer(session.clone(), second, Reply::Options(vec![2]))
        .await
        .unwrap();
    assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);

    // The mode is the same, so the change did not run.
    let (results, is_told) = last_request(&llm);
    assert!(is_told);
    assert!(results[1].contains("go on with the plan"), "{results:?}");
    assert!(results[2].contains("plan mode"), "{results:?}");
    assert_eq!(results[3], "the plan is empty");
    assert!(!dir.path().join("work/a.txt").exists());
    let log = a.log(&session).await;
    check_log(&log);
    assert!(
        !log.iter()
            .any(|e| matches!(e, SessionEvent::ModeChanged { .. }))
    );
    a.stop().await;
}
