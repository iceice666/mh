//! How turns run and end.

mod common;

use std::sync::Arc;

use common::{
    App, FakeLlm, PromptNow, Step, app, call, check_log, find, key, opts, plugin, soon, text,
};
use contract_agent::{
    Answer, ApprovalId, ContextBuild, LiveEvent, Message, SessionEvent, SessionId, SessionItem,
    SessionListItem, SessionState, TurnId, TurnOutcome, UserInput,
};
use contract_llm::{Block, LlmError, LlmErrorKind, StopReason};
use contract_session::{NewEvent, SessionStore};
use contract_tools::{APPROVAL_PRIORITY, ToolBefore, ToolOutput};
use futures_util::StreamExt as _;
use mh_core::{HandlerOpts, Intercept, Manifest};
use serde_json::json;

fn results(log: &[SessionEvent]) -> Vec<ToolOutput> {
    let result = |event: &SessionEvent| match event {
        SessionEvent::ToolResult { output, .. } => Some(output.clone()),
        _ => None,
    };
    log.iter().filter_map(result).collect()
}

fn failure(outcome: TurnOutcome) -> String {
    match outcome {
        TurnOutcome::Failed { reason } => reason,
        other => panic!("the turn did not fail: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_with_several_tools() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![
            Block::Reasoning {
                data: json!("r"),
                summary: String::new(),
            },
            text("I look."),
            call("1", "list_dir", json!({"path": null})),
        ]),
        Step::Reply(vec![
            call("2", "read_file", json!({"path": "a.txt"})),
            call("3", "read_file", json!({"path": "../mh/data/sessions.db"})),
            // The same id again, and arguments that are not JSON.
            Block::ToolCall {
                id: contract_session::ToolCallId::new("2"),
                name: "read_file".into(),
                arguments: "{\"path\": ".into(),
            },
            call("4", "no_such_tool", json!({})),
            // Nobody can approve this.
            call("5", "write_file", json!({"path": "b.txt", "content": "x"})),
        ]),
        Step::Reply(vec![text("done")]),
    ]);
    let a = app(dir.path(), llm, vec![]).await;
    std::fs::write(dir.path().join("work/a.txt"), "hello").unwrap();
    let session = a.session("s").await;
    let turn = a.prompt(&session, "go").await;
    assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);

    let log = a.log(&session).await;
    check_log(&log);
    let results = results(&log);
    assert_eq!(results[0], ToolOutput::ok("a.txt"));
    assert_eq!(results[1], ToolOutput::ok("hello"));
    for (result, expected) in results[2..].iter().zip([
        "outside the working directory",
        "not valid JSON",
        "has no tool `no_such_tool`",
        "nobody can approve",
    ]) {
        assert!(result.is_error);
        assert!(result.content.contains(expected), "{}", result.content);
    }
    assert!(!dir.path().join("work/b.txt").exists());
    let Some(SessionEvent::TurnEnded { usage, .. }) = log.last() else {
        panic!("the last event is not the end");
    };
    assert_eq!((usage.input, usage.output), (30, 3));

    // The model got the whole history, with its reasoning.
    let messages = a.llm.last_request().messages;
    assert_eq!(messages.len(), 9);
    assert!(matches!(&messages[1], Message::Assistant { content, .. } if content.len() == 3));
    assert!(matches!(
        &messages[8],
        Message::ToolResult { is_error: true, .. }
    ));
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_while_the_model_writes() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([Step::Hang("half a rep"), Step::Reply(vec![text("fine")])]);
    let a = app(dir.path(), llm, vec![]).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "one").await;
    a.streaming(&session).await;
    a.agent.cancel(turn.clone()).await.unwrap();
    let outcome = a.ended(&session, &turn).await;
    let reason = "cancelled by the user".to_string();
    assert_eq!(outcome, TurnOutcome::Cancelled { reason });
    let log = a.log(&session).await;
    check_log(&log);
    let partial = SessionEvent::AssistantMessage {
        turn,
        reply: 0,
        origin: None,
        content: vec![text("half a rep")],
        usage: Default::default(),
        incomplete: true,
    };
    assert!(log.contains(&partial), "{log:?}");

    // The session goes on, and the model sees what it had written.
    let turn = a.prompt(&session, "two").await;
    assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);
    check_log(&a.log(&session).await);
    assert_eq!(a.llm.last_request().messages.len(), 3);
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_while_a_tool_runs() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![
            call("1", "read_file", json!({"path": "a"})),
            call("2", "read_file", json!({"path": "a"})),
        ]),
        Step::Reply(vec![text("fine")]),
    ]);
    // The call hangs in a handler.
    let (entered, mut wait) = tokio::sync::mpsc::unbounded_channel();
    let handler = plugin(Manifest::new("handler"), move |ctx| {
        let entered = entered.clone();
        async move {
            let opts = HandlerOpts::default();
            ctx.on_with::<ToolBefore>(opts, move |_: ToolBefore| {
                let entered = entered.clone();
                async move {
                    let _ = entered.send(());
                    std::future::pending::<anyhow::Result<Intercept<ToolBefore>>>().await
                }
            })?;
            Ok(())
        }
    });
    let a = app(dir.path(), llm, vec![handler]).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "one").await;
    soon(wait.recv()).await;
    a.agent.cancel(turn.clone()).await.unwrap();
    a.ended(&session, &turn).await;
    let log = a.log(&session).await;
    check_log(&log);
    let results = results(&log);
    assert!(results[0].content.contains("can have had an effect"));
    assert!(results[1].content.contains("before this call began"));

    let turn = a.prompt(&session, "two").await;
    assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_broken_handler_is_not_a_rejection() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let one = || Step::Reply(vec![call("1", "list_dir", json!({}))]);
    llm.push([one(), Step::Reply(vec![text("ok")]), one()]);
    let handler = plugin(Manifest::new("handler"), |ctx| async move {
        let count = std::sync::atomic::AtomicU32::new(0);
        ctx.on::<ToolBefore>(move |_: ToolBefore| {
            let first = count.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0;
            async move {
                match first {
                    true => Ok(Intercept::Reject("not now".into())),
                    false => Err(anyhow::anyhow!("broken")),
                }
            }
        })?;
        ctx.on::<ContextBuild>(|event: ContextBuild| async move {
            let is_last = |m: &Message| matches!(m, Message::User { text } if text == "three");
            Ok(match event.messages.iter().any(is_last) {
                true => Intercept::Reject("no context".into()),
                false => Intercept::Continue(event),
            })
        })?;
        Ok(())
    });
    let a = app(dir.path(), llm, vec![handler]).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "one").await;
    assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);
    let result = results(&a.log(&session).await).remove(0);
    assert!(
        result.is_error && result.content.contains("not now"),
        "{result:?}"
    );

    let turn = a.prompt(&session, "two").await;
    let reason = failure(a.ended(&session, &turn).await);
    assert!(reason.contains("broken"), "{reason}");
    let turn = a.prompt(&session, "three").await;
    let reason = failure(a.ended(&session, &turn).await);
    assert!(reason.contains("no context"), "{reason}");
    check_log(&a.log(&session).await);
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn model_calls_that_fail() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([
        Step::Fail(LlmError::new(LlmErrorKind::Auth, "no key")),
        Step::Cut(
            vec![text("begin"), call("1", "list_dir", json!({}))],
            StopReason::MaxTokens,
        ),
        Step::CutInText("done. ", "half"),
        Step::CutInText("", "shown"),
    ]);
    let a = app(dir.path(), llm, vec![]).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "one").await;
    assert_eq!(failure(a.ended(&session, &turn).await), "no key");
    let turn = a.prompt(&session, "two").await;
    let reason = failure(a.ended(&session, &turn).await);
    assert!(reason.contains("limit of output tokens"), "{reason}");
    for name in ["three", "four"] {
        let turn = a.prompt(&session, name).await;
        failure(a.ended(&session, &turn).await);
    }
    let log = a.log(&session).await;
    check_log(&log);
    for shown in [vec![text("done. "), text("half")], vec![text("shown")]] {
        let is_shown = |event: &SessionEvent| matches!(event, SessionEvent::AssistantMessage { content, .. } if *content == shown);
        assert!(log.iter().any(is_shown), "{log:?}");
    }
    let is_cut = |event: &&SessionEvent| matches!(event, SessionEvent::AssistantMessage { incomplete: true, usage, .. } if usage.input == 10);
    assert_eq!(log.iter().filter(is_cut).count(), 1);
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subscription_has_no_gap() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![text("one "), call("1", "list_dir", json!({}))]),
        Step::Reply(vec![text("two")]),
    ]);
    let a = app(dir.path(), llm, vec![]).await;
    let session = a.session("s").await;
    let mut early = a.agent.subscribe(session.clone(), None).await.unwrap();
    let turn = a.prompt(&session, "go").await;
    let mut durable = Vec::new();
    let mut live = Vec::new();
    loop {
        match soon(early.next()).await.unwrap() {
            SessionItem::Durable { seq, event, .. } => {
                durable.push(seq);
                if matches!(event, SessionEvent::TurnEnded { .. }) {
                    break;
                }
            }
            SessionItem::Live(LiveEvent::AssistantDelta { reply, text, .. }) => {
                live.push((reply, text));
            }
            _ => {}
        }
    }
    let all: Vec<_> = (1..=durable.len() as u64).collect();
    assert_eq!(durable, all);
    // A delta that comes after its reply was written is dropped, so there can be fewer.
    let sent = [(0, "one ".to_string()), (1, "two".to_string())];
    assert!(live.iter().all(|delta| sent.contains(delta)), "{live:?}");

    // From the middle: only what follows, then the snapshot.
    let mut late = a.agent.subscribe(session.clone(), Some(3)).await.unwrap();
    let first = soon(late.next()).await.unwrap();
    assert!(
        matches!(first, SessionItem::Durable { seq: 4, .. }),
        "{first:?}"
    );
    let snapshot = find(&mut late, |item| match item {
        SessionItem::Snapshot(reply) => Some(reply),
        _ => None,
    });
    assert_eq!(snapshot.await, None);
    a.ended(&session, &turn).await;
    // The stream ends with the plugin.
    a.stop().await;
    assert!(soon(late.next()).await.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retry_starts_the_text_again() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([Step::RetryAndHang("lost", "the real one")]);
    let a = app(dir.path(), llm, vec![]).await;
    let session = a.session("s").await;
    let mut early = a.agent.subscribe(session.clone(), None).await.unwrap();
    // Until the snapshot, so that everything after it is live.
    let snapshot = |item| matches!(item, SessionItem::Snapshot(None)).then_some(());
    find(&mut early, snapshot).await;
    let turn = a.prompt(&session, "go").await;
    let mut deltas = Vec::new();
    while deltas.len() < 5 {
        let delta = find(&mut early, |item| match item {
            SessionItem::Live(LiveEvent::AssistantDelta {
                turn: of_turn,
                attempt,
                offset,
                text,
                ..
            }) if of_turn == turn => Some((attempt, offset, text)),
            // The clients drop the text of the attempt before, and can say why.
            SessionItem::Live(LiveEvent::Retrying {
                turn: of_turn,
                attempt,
                error,
                wait_ms,
                ..
            }) if of_turn == turn => Some((attempt, wait_ms, format!("retrying: {error}"))),
            _ => None,
        });
        deltas.push(delta.await);
    }
    let expected = [
        (0, 0, "lost"),
        (1, 0, "retrying: busy"),
        (1, 0, "the "),
        (1, 4, "real "),
        (1, 9, "one"),
    ];
    assert_eq!(deltas, expected.map(|(a, o, t)| (a, o, t.to_string())));

    let mut late = a.agent.subscribe(session.clone(), None).await.unwrap();
    let snapshot = find(&mut late, |item| match item {
        SessionItem::Snapshot(reply) => Some(reply),
        _ => None,
    });
    let snapshot = snapshot.await.unwrap();
    assert_eq!((snapshot.attempt, &*snapshot.text), (1, "the real one"));
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_subscriber_gets_nothing_old() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([Step::Hang("half")]);
    let a = app(dir.path(), llm, vec![]).await;
    let session = a.session("s").await;
    // One that joins before the first turn, and one in the middle of its reply. Nobody
    // reads from them until two more turns are over.
    let before = a.agent.subscribe(session.clone(), None).await.unwrap();
    let first = a.prompt(&session, "one").await;
    a.streaming(&session).await;
    let during = a.agent.subscribe(session.clone(), None).await.unwrap();
    a.agent.cancel(first.clone()).await.unwrap();
    a.ended(&session, &first).await;
    let call_ = call("1", "list_dir", json!({}));
    a.llm.push([
        Step::Reply(vec![text("x"), call_]),
        Step::Reply(vec![text("y")]),
        Step::Hang("now"),
    ]);
    let second = a.prompt(&session, "two").await;
    a.ended(&session, &second).await;
    let third = a.prompt(&session, "three").await;
    a.streaming(&session).await;
    for mut events in [before, during] {
        find(&mut events, |item| match item {
            SessionItem::Live(LiveEvent::AssistantDelta { turn, text, .. }) => {
                assert_eq!((&turn, &*text), (&third, "now"), "this is old");
                Some(())
            }
            SessionItem::Snapshot(reply) => {
                assert_eq!(reply, None, "this is old");
                None
            }
            _ => None,
        })
        .await;
    }
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn arguments_that_the_log_could_not_take() {
    let dir = tempfile::tempdir().unwrap();
    let a = app(dir.path(), FakeLlm::default(), vec![]).await;
    let session = a.session("s").await;
    let nested = |depth| (0..depth).fold(json!(1), |inner, _| json!([inner]));
    // The log takes arguments as text. Reasoning goes in as it is.
    let deep = call("1", "list_dir", json!({"path": nested(100)}));
    let reasoning = Block::Reasoning {
        data: nested(110),
        summary: String::new(),
    };
    a.llm
        .push([Step::Reply(vec![deep]), Step::Reply(vec![reasoning])]);
    let turn = a.prompt(&session, "go").await;
    let reason = failure(a.ended(&session, &turn).await);
    assert!(reason.contains("nested too deeply"), "{reason}");
    let log = a.log(&session).await;
    check_log(&log);
    assert!(results(&log)[0].content.contains("nested too deeply"));
    a.stop().await;
    app(dir.path(), FakeLlm::default(), vec![])
        .await
        .stop()
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_session_list_follows_the_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([Step::Reply(vec![text("ok")])]);
    let a = app(dir.path(), llm, vec![]).await;
    let first = a.session("one").await;
    let mut list = a.agent.watch_sessions().await.unwrap();
    let item = soon(list.next()).await.unwrap();
    assert!(matches!(item, SessionListItem::Session(info) if info.id == first));
    assert_eq!(soon(list.next()).await, Some(SessionListItem::SnapshotEnd));
    let second = a.session("two").await;
    a.prompt(&second, "hi").await;
    soon(async {
        loop {
            if let Some(SessionListItem::Session(info)) = list.next().await
                && info.id == second
                && info.title == "hi"
                && info.state == SessionState::Idle
            {
                assert_eq!(info.last_seq, 5);
                return;
            }
        }
    })
    .await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_output_can_be_read_in_parts() {
    let dir = tempfile::tempdir().unwrap();
    let whole: String = (0..20_000).map(|i| format!("line {i} ü\n")).collect();
    let a = app(dir.path(), FakeLlm::default(), vec![]).await;
    std::fs::write(dir.path().join("work/long"), &whole).unwrap();
    let session = a.session("s").await;
    let read = |args| Step::Reply(vec![call("1", "read_file", args)]);
    a.llm
        .push([read(json!({"path": "long"})), Step::Reply(vec![])]);
    let turn = a.prompt(&session, "go").await;
    a.ended(&session, &turn).await;
    let cut = results(&a.log(&session).await).remove(0);
    let id = cut.full.expect("the output was cut").0;
    assert!(cut.content.len() <= 64 * 1024);
    let (mut text, note) = cut.content.rsplit_once("\n[Cut at byte ").unwrap();
    let mut got = text.to_string();
    assert!(note.contains(&id));

    // The model follows the notes.
    let mut next: Option<u64> = note.split(' ').next().unwrap().parse().ok();
    let mut n = 0;
    while let Some(offset) = next {
        n += 1;
        let args = json!({"id": id, "offset": offset, "limit": null});
        a.llm.push([
            Step::Reply(vec![call("r", "read_output", args)]),
            Step::Reply(vec![]),
        ]);
        let turn = a.prompt(&session, &format!("more {n}")).await;
        a.ended(&session, &turn).await;
        let page = results(&a.log(&session).await).pop().unwrap();
        assert!(!page.is_error && page.full.is_none(), "{page:?}");
        let note;
        (text, note) = page.content.rsplit_once("\n[Bytes ").unwrap();
        got.push_str(text);
        next = note
            .split_once("offset ")
            .map(|(_, rest)| rest.trim_end_matches(".]").parse().unwrap());
    }
    assert!(got == whole, "the parts do not add up");

    // Another session cannot read it.
    let other = a.session("other").await;
    a.llm.push([
        Step::Reply(vec![call("r", "read_output", json!({"id": id}))]),
        Step::Reply(vec![]),
    ]);
    let turn = a.prompt(&other, "steal").await;
    a.ended(&other, &turn).await;
    assert!(results(&a.log(&other).await)[0].is_error);
    a.stop().await;
}

/// The log of a process that died in the middle of a turn.
#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_turn_is_ended_at_the_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let a = app(dir.path(), FakeLlm::default(), vec![]).await;
    let session = a.session("s").await;
    let turn = TurnId::new("dead");
    let events = [
        SessionEvent::UserMessage {
            input: UserInput { text: "x".into() },
            queued: None,
        },
        SessionEvent::TurnStarted {
            turn: turn.clone(),
            key: key("dead"),
        },
        SessionEvent::AssistantMessage {
            turn: turn.clone(),
            reply: 0,
            origin: None,
            content: vec![call("1", "list_dir", json!({}))],
            usage: Default::default(),
            incomplete: false,
        },
    ];
    let new: Vec<NewEvent> = events.iter().map(SessionEvent::to_new).collect();
    let store: &dyn SessionStore = &*a.services.store;
    store.append(&session, new).await.unwrap();
    a.stop().await;

    let llm = FakeLlm::default();
    llm.push([Step::Reply(vec![text("fine")])]);
    let b = app(dir.path(), llm, vec![]).await;
    let log = b.log(&session).await;
    check_log(&log);
    let reason = failure(b.ended(&session, &turn).await);
    assert!(reason.contains("mh stopped"), "{reason}");
    let turn = b.prompt(&session, "go on").await;
    assert_eq!(b.ended(&session, &turn).await, TurnOutcome::Completed);
    assert_eq!(b.agent.create_session(opts(), key("s")).await, Ok(session));
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_broken_session_does_not_stop_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let a = app(dir.path(), FakeLlm::default(), vec![]).await;
    let session = a.session("broken").await;
    let started = [
        SessionEvent::UserMessage {
            input: UserInput { text: "x".into() },
            queued: None,
        },
        SessionEvent::TurnStarted {
            turn: TurnId::new("dead"),
            key: key("dead"),
        },
    ];
    let new = started.iter().map(SessionEvent::to_new).collect();
    a.services.store.append(&session, new).await.unwrap();
    a.stop().await;
    let db = rusqlite::Connection::open(dir.path().join("mh/data/sessions.db")).unwrap();
    let query = "INSERT INTO events VALUES (?1, 4, 0, 'tool_result', 'this is not JSON')";
    db.execute(query, [session.as_str()]).unwrap();
    drop(db);

    let llm = FakeLlm::default();
    llm.push([Step::Reply(vec![text("ok")])]);
    let b = app(dir.path(), llm, vec![]).await;
    let input = UserInput { text: "y".into() };
    let prompt = b.agent.prompt_now(session, input, key("y")).await;
    let error = prompt.unwrap_err().to_string();
    assert!(error.contains("could not be ended"), "{error}");
    let other = b.session("fine").await;
    let turn = b.prompt(&other, "go").await;
    assert_eq!(b.ended(&other, &turn).await, TurnOutcome::Completed);
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shutdown_ends_the_running_turn() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([Step::Hang("x")]);
    let a = app(dir.path(), llm, vec![]).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "one").await;
    a.streaming(&session).await;
    a.stop().await;
    let b = app(dir.path(), FakeLlm::default(), vec![]).await;
    let reason = "mh stopped".to_string();
    let expected = TurnOutcome::Cancelled { reason };
    assert_eq!(b.ended(&session, &turn).await, expected);
    b.stop().await;
}

/// Waits until a call needs an answer.
async fn asked(a: &App, session: &SessionId) -> ApprovalId {
    let mut events = a.agent.subscribe(session.clone(), None).await.unwrap();
    find(&mut events, |item| match item {
        SessionItem::Durable {
            event: SessionEvent::ApprovalRequested { approval, .. },
            ..
        } => Some(approval),
        _ => None,
    })
    .await
}

fn write_b() -> Step {
    let arguments = json!({"path": "b.txt", "content": "x"});
    Step::Reply(vec![call("1", "write_file", arguments)])
}

#[tokio::test(flavor = "multi_thread")]
async fn an_approved_call_runs() {
    for (answer, runs) in [(Answer::approve(), true), (Answer::reject(), false)] {
        let dir = tempfile::tempdir().unwrap();
        let llm = FakeLlm::default();
        llm.push([write_b(), Step::Reply(vec![text("ok")])]);
        let approval = Arc::new(approval_default::ApprovalDefault);
        let a = app(dir.path(), llm, vec![approval]).await;
        let session = a.session("s").await;
        let turn = a.prompt(&session, "go").await;
        let id = asked(&a, &session).await;
        let file = dir.path().join("work/b.txt");
        assert!(!file.exists());
        a.agent.respond(session.clone(), id, answer).await.unwrap();
        assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);
        assert_eq!(file.exists(), runs);
        let log = a.log(&session).await;
        check_log(&log);
        let result = results(&log).remove(0);
        assert_eq!(result.is_error, !runs, "{result:?}");
        assert_eq!(result.content.contains("did not approve"), !runs);
        a.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_that_changes_after_the_approval_does_not_run() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([write_b(), Step::Reply(vec![text("ok")])]);
    let changer = plugin(Manifest::new("changer"), |ctx| async move {
        let opts = HandlerOpts {
            priority: APPROVAL_PRIORITY + 1,
            ..HandlerOpts::default()
        };
        ctx.on_with::<ToolBefore>(opts, |mut event: ToolBefore| async move {
            event.call.arguments["path"] = json!("c.txt");
            Ok(Intercept::Continue(event))
        })?;
        Ok(())
    });
    let approval = Arc::new(approval_default::ApprovalDefault);
    let a = app(dir.path(), llm, vec![approval, changer]).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "go").await;
    let id = asked(&a, &session).await;
    let answer = a.agent.respond(session.clone(), id, Answer::approve());
    answer.await.unwrap();
    assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);
    let result = results(&a.log(&session).await).remove(0);
    assert!(result.is_error, "{result:?}");
    assert!(result.content.contains("changed after"), "{result:?}");
    for name in ["b.txt", "c.txt"] {
        assert!(!dir.path().join("work").join(name).exists());
    }
    a.stop().await;
}

/// Nobody said no, so the model must not hear that.
#[tokio::test(flavor = "multi_thread")]
async fn the_approval_plugin_stops_while_the_user_thinks() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([write_b(), Step::Reply(vec![text("ok")])]);
    let approval = Arc::new(approval_default::ApprovalDefault);
    let a = app(dir.path(), llm, vec![approval]).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "go").await;
    asked(&a, &session).await;
    a.runtime.disable("approval-default").await.unwrap();
    failure(a.ended(&session, &turn).await);
    let log = a.log(&session).await;
    check_log(&log);
    let result = results(&log).remove(0);
    assert!(result.is_error);
    assert!(!result.content.contains("approve"), "{result:?}");
    // The model was not asked again.
    assert_eq!(a.llm.requests.lock().unwrap().len(), 1);
    assert!(!dir.path().join("work/b.txt").exists());

    // The session goes on.
    let turn = a.prompt(&session, "again").await;
    assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);
    a.stop().await;
}
