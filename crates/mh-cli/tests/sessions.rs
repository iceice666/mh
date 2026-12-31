//! What the user does with a session apart from talking: its name, its mode, the rules
//! that it keeps, its end.

mod common;

use std::path::Path;
use std::sync::Arc;

use common::{App, FakeLlm, Step, app, call, check_log, find, key, opts, soon, text};
use contract_agent::{
    AgentError, Answer, ApprovalId, Effort, EventStream, LiveEvent, Mode, ModelId, ModelInfo,
    Outcome, ParentTurn, ProviderId, Remember, RenamedBy, Rule, RuleScope, Secret, SessionEvent,
    SessionId, SessionInfo, SessionItem, SessionListItem, SessionOpts, TurnOutcome,
};
use contract_llm::{Block, KeySource};
use contract_tools::ToolOutput;
use futures_util::StreamExt as _;
use mh_core::Plugin;
use serde_json::json;
use tokio::sync::mpsc;

async fn info(a: &App, session: &SessionId) -> SessionInfo {
    let all = a.agent.list_sessions(None, 200).await.unwrap().sessions;
    let found = all.into_iter().find(|info| info.id == *session);
    found.expect("the session is in the list")
}

fn results(log: &[SessionEvent]) -> Vec<ToolOutput> {
    let result = |event: &SessionEvent| match event {
        SessionEvent::ToolResult { output, .. } => Some(output.clone()),
        _ => None,
    };
    log.iter().filter_map(result).collect()
}

fn approval() -> Vec<Arc<dyn Plugin>> {
    vec![
        Arc::new(approval_default::ApprovalDefault),
        Arc::new(tool_shell::ToolShell::default()),
    ]
}

fn write(id: &str, path: &str) -> Block {
    call(id, "write_file", json!({"path": path, "content": "x"}))
}

fn shell(id: &str, command: &str) -> Block {
    call(id, "shell", json!({"command": command}))
}

/// The next request for an approval, with the rules that it offers.
async fn asked(events: &mut EventStream) -> (ApprovalId, Vec<Rule>) {
    find(events, |item| match item {
        SessionItem::Durable {
            event:
                SessionEvent::ApprovalRequested {
                    approval, offers, ..
                },
            ..
        } => Some((approval, offers)),
        _ => None,
    })
    .await
}

/// Runs a turn in which nobody is asked. Returns the results of its calls.
async fn run(a: &App, session: &SessionId, name: &str) -> Vec<ToolOutput> {
    let before = a.log(session).await.len();
    let turn = a.prompt(session, name).await;
    assert_eq!(a.ended(session, &turn).await, TurnOutcome::Completed);
    let log = a.log(session).await;
    check_log(&log);
    let asks = |event: &SessionEvent| matches!(event, SessionEvent::ApprovalRequested { .. });
    assert!(
        !log[before..].iter().any(asks),
        "{name}: somebody was asked"
    );
    results(&log[before..])
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_has_a_name() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let (parts, slow) = mpsc::unbounded_channel();
    llm.push([Step::Slow(slow)]);
    let a = app(dir.path(), llm, vec![]).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "  the first\nmessage").await;
    let rename = |title: Option<&str>| {
        let title = title.map(str::to_string);
        a.agent.rename_session(session.clone(), title)
    };
    assert_eq!(info(&a, &session).await.title, "the first message");

    // Also while a turn runs: the model does not see the name.
    let before = info(&a, &session).await;
    rename(Some("  Fix the parser ")).await.unwrap();
    let renamed = info(&a, &session).await;
    assert_eq!(renamed.title, "Fix the parser");
    // A new name does not move the session up in a list.
    assert_eq!(renamed.active_at, before.active_at);
    assert_eq!(renamed.last_seq, before.last_seq + 1);
    rename(Some("Fix the parser")).await.unwrap();
    assert_eq!(info(&a, &session).await.last_seq, renamed.last_seq);

    for wrong in ["", "   ", "a\nb", &"x".repeat(201)] {
        let refused = rename(Some(wrong)).await;
        assert!(
            matches!(refused, Err(AgentError::InvalidTitle(_))),
            "{wrong:?}"
        );
    }
    rename(Some(&"é".repeat(200))).await.unwrap();
    rename(Some("Fix the parser")).await.unwrap();
    drop(parts);
    a.ended(&session, &turn).await;
    let log = a.log(&session).await;
    check_log(&log);
    let named = SessionEvent::SessionRenamed {
        title: Some("Fix the parser".into()),
        by: RenamedBy::User,
    };
    assert!(log.contains(&named));
    a.stop().await;

    let b = app(dir.path(), FakeLlm::default(), vec![]).await;
    assert_eq!(info(&b, &session).await.title, "Fix the parser");
    let back = b.agent.rename_session(session.clone(), None);
    back.await.unwrap();
    assert_eq!(info(&b, &session).await.title, "the first message");
    let unknown = b.agent.rename_session(SessionId::new("none"), None).await;
    assert!(matches!(unknown, Err(AgentError::NotFound(_))));
    b.stop().await;
}

/// A parent session with a turn that hangs, and a child session of that turn.
async fn family(a: &App) -> (SessionId, SessionId, contract_agent::TurnId) {
    let parent = a.session("parent").await;
    let turn = a.prompt(&parent, "p").await;
    a.streaming(&parent).await;
    let of_turn = SessionOpts {
        parent: Some(ParentTurn {
            session: parent.clone(),
            turn: turn.clone(),
        }),
        ..opts()
    };
    let child = a.agent.create_session(of_turn, key("child"));
    (parent, child.await.unwrap(), turn)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_archived_session_stays_in_the_list() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([Step::Hang("x")]);
    let a = app(dir.path(), llm, vec![]).await;
    let (parent, child, turn) = family(&a).await;
    let other = a.session("other").await;
    let mut list = a.agent.watch_sessions().await.unwrap();
    while soon(list.next()).await != Some(SessionListItem::SnapshotEnd) {}

    let archive = |session: &SessionId, archived| a.agent.set_archived(session.clone(), archived);
    archive(&parent, true).await.unwrap();
    archive(&parent, true).await.unwrap();
    // The sessions below it follow, and who watches the list hears of both.
    let mut heard = Vec::new();
    while heard.len() < 2 {
        if let Some(SessionListItem::Session(info)) = soon(list.next()).await {
            assert!(info.archived, "{info:?}");
            heard.push(info.id);
        }
    }
    heard.sort();
    let mut expected = [parent.clone(), child.clone()];
    expected.sort();
    assert_eq!(heard, expected);
    assert!(!info(&a, &other).await.archived);
    assert_eq!(archive(&child, false).await, Err(AgentError::SessionClosed));

    a.agent.cancel(turn.clone()).await.unwrap();
    a.ended(&parent, &turn).await;
    a.stop().await;
    let b = app(dir.path(), FakeLlm::default(), vec![]).await;
    assert!(info(&b, &parent).await.archived);
    assert!(info(&b, &child).await.archived);
    b.agent.set_archived(parent.clone(), false).await.unwrap();
    assert!(!info(&b, &parent).await.archived);
    assert!(!info(&b, &child).await.archived);
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_session_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let long = "x".repeat(70_000);
    let read = |id: &str| Step::Reply(vec![call(id, "read_file", json!({"path": "long.txt"}))]);
    let done = || Step::Reply(vec![text("ok")]);
    llm.push([Step::Hang("x"), read("1"), done(), read("2"), done()]);
    let a = app(dir.path(), llm, vec![]).await;
    std::fs::write(dir.path().join("work/long.txt"), long).unwrap();
    let (parent, child, turn) = family(&a).await;
    let other = a.session("other").await;
    let delete = |session: &SessionId| a.agent.delete_session(session.clone());

    // Not while it runs, and not the child alone.
    assert_eq!(delete(&parent).await, Err(AgentError::SessionBusy));
    assert_eq!(delete(&child).await, Err(AgentError::SessionClosed));
    a.agent.cancel(turn.clone()).await.unwrap();
    a.ended(&parent, &turn).await;
    // Both have an output that was too long for the log. Only one of them has to stay.
    let outputs = dir.path().join("mh/data/outputs");
    for session in [&other, &parent] {
        let turn = a.prompt(session, "read").await;
        assert_eq!(a.ended(session, &turn).await, TurnOutcome::Completed);
        assert!(outputs.join(session.as_str()).exists());
    }

    let mut list = a.agent.watch_sessions().await.unwrap();
    while soon(list.next()).await != Some(SessionListItem::SnapshotEnd) {}
    let mut open = a.agent.subscribe(child.clone(), None).await.unwrap();
    find(&mut open, |item| {
        matches!(item, SessionItem::Snapshot(_)).then_some(())
    })
    .await;

    delete(&parent).await.unwrap();
    // The subscription that was open ends, and the list says which ones are gone.
    assert_eq!(soon(open.next()).await, Some(SessionItem::Reset));
    assert_eq!(soon(open.next()).await, None);
    let mut removed = Vec::new();
    while removed.len() < 2 {
        if let Some(SessionListItem::Removed(id)) = soon(list.next()).await {
            removed.push(id);
        }
    }
    assert!(removed.contains(&parent) && removed.contains(&child));
    for gone in [&parent, &child] {
        let subscribed = a.agent.subscribe(gone.clone(), None).await;
        assert!(matches!(subscribed, Err(AgentError::NotFound(_))));
        assert!(!outputs.join(gone.as_str()).exists());
        let store = &a.services.store;
        assert!(store.read(gone, 0, 10).await.unwrap().is_empty());
    }
    let left = a.agent.list_sessions(None, 10).await.unwrap().sessions;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, other);
    assert!(outputs.join(other.as_str()).exists());
    // Again, so that a request can be sent twice.
    delete(&parent).await.unwrap();
    delete(&SessionId::new("never")).await.unwrap();
    assert_eq!(a.log(&other).await.len(), 7);
    a.stop().await;

    let b = app(dir.path(), FakeLlm::default(), vec![]).await;
    let left = b.agent.list_sessions(None, 10).await.unwrap().sessions;
    assert_eq!(left.len(), 1);
    // The key of the deleted session is free again.
    let again = b.session("parent").await;
    assert_ne!(again, parent);
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_mode_says_how_much_the_user_is_asked() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let done = || Step::Reply(vec![text("ok")]);
    llm.push([
        Step::Reply(vec![
            write("1", "a.txt"),
            call(
                "e",
                "edit_file",
                json!({"path": "a.txt", "old": "x", "new": "y"}),
            ),
            shell("2", "echo hi > b.txt"),
        ]),
        done(),
        Step::Reply(vec![shell("3", "echo hi > c.txt")]),
        done(),
        Step::Reply(vec![write("4", "d.txt"), write("5", "e.txt")]),
        done(),
        Step::Reply(vec![write("6", "f.txt")]),
        done(),
    ]);
    let a = app(dir.path(), llm, approval()).await;
    let made = SessionOpts {
        mode: Mode::AcceptEdits,
        ..opts()
    };
    let session = a.agent.create_session(made, key("s")).await.unwrap();
    assert_eq!(info(&a, &session).await.mode, Mode::AcceptEdits);
    let exists = |name: &str| dir.path().join("work").join(name).exists();
    let mut events = a.agent.subscribe(session.clone(), None).await.unwrap();

    // Changes of files are allowed, and everything else is asked about.
    let turn = a.prompt(&session, "one").await;
    let (id, _) = asked(&mut events).await;
    let written = std::fs::read_to_string(dir.path().join("work/a.txt"));
    assert_eq!(written.unwrap(), "y");
    assert!(!exists("b.txt"));
    let reject = Answer::Reject {
        note: Some("  do not write there ".into()),
    };
    a.agent.respond(session.clone(), id, reject).await.unwrap();
    a.ended(&session, &turn).await;
    let rejected = results(&a.log(&session).await).remove(2);
    // The model reads what the user wants in place of it.
    assert!(rejected.is_error, "{rejected:?}");
    assert!(
        rejected.content.ends_with("says: do not write there"),
        "{rejected:?}"
    );

    a.agent.set_mode(session.clone(), Mode::Full).await.unwrap();
    assert!(run(&a, &session, "two").await.iter().all(|r| !r.is_error));
    assert!(exists("c.txt"));

    // A change in the middle of a turn counts for the next call.
    a.agent.set_mode(session.clone(), Mode::Ask).await.unwrap();
    let turn = a.prompt(&session, "three").await;
    let (id, _) = asked(&mut events).await;
    a.agent
        .set_mode(session.clone(), Mode::AcceptEdits)
        .await
        .unwrap();
    a.agent
        .respond(session.clone(), id, Answer::approve())
        .await
        .unwrap();
    assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);
    assert!(exists("d.txt") && exists("e.txt"));
    let log = a.log(&session).await;
    check_log(&log);
    let asks = |event: &&SessionEvent| matches!(event, SessionEvent::ApprovalRequested { .. });
    assert_eq!(log.iter().filter(asks).count(), 2);

    // While a plan is made, nothing is changed and nobody is asked.
    a.agent.set_mode(session.clone(), Mode::Plan).await.unwrap();
    let refused = run(&a, &session, "four").await.remove(0);
    assert!(
        refused.is_error && refused.content.contains("plan mode"),
        "{refused:?}"
    );
    assert!(!exists("f.txt"));
    a.stop().await;

    let b = app(dir.path(), FakeLlm::default(), vec![]).await;
    assert_eq!(info(&b, &session).await.mode, Mode::Plan);
    b.stop().await;
}

/// The plugin approves, not the mode.
#[tokio::test(flavor = "multi_thread")]
async fn without_the_approval_plugin_no_mode_allows_a_change() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![write("1", "a.txt")]),
        Step::Reply(vec![text("ok")]),
    ]);
    let a = app(dir.path(), llm, vec![]).await;
    let made = SessionOpts {
        mode: Mode::Full,
        ..opts()
    };
    let session = a.agent.create_session(made, key("s")).await.unwrap();
    let refused = run(&a, &session, "go").await.remove(0);
    assert!(refused.is_error, "{refused:?}");
    assert!(
        refused.content.contains("nobody can approve"),
        "{refused:?}"
    );
    assert!(!dir.path().join("work/a.txt").exists());
    a.stop().await;
}

fn test_rule() -> Rule {
    Rule {
        tool: "shell".into(),
        prefix: Some("echo one".into()),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_can_be_kept_for_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let done = || Step::Reply(vec![text("ok")]);
    llm.push([
        Step::Reply(vec![shell("1", "echo one > a.txt")]),
        done(),
        Step::Reply(vec![shell("2", "echo one two")]),
        done(),
        Step::Reply(vec![
            shell("3", "echo one"),
            shell("4", "echo one; touch b.txt"),
        ]),
        done(),
        // The other session.
        Step::Reply(vec![shell("5", "echo one")]),
        done(),
    ]);
    let a = app(dir.path(), llm, approval()).await;
    let session = a.session("s").await;
    let mut events = a.agent.subscribe(session.clone(), None).await.unwrap();
    let respond = |id: ApprovalId, answer: Answer| a.agent.respond(session.clone(), id, answer);
    let keep = |rule: Rule, scope| Answer::Approve {
        remember: Some(Remember { rule, scope }),
    };

    // A command that writes to a file gets no rule: the rule would allow any file.
    let turn = a.prompt(&session, "one").await;
    let (id, offers) = asked(&mut events).await;
    assert_eq!(offers, []);
    let not_offered = respond(id.clone(), keep(test_rule(), RuleScope::Session)).await;
    assert!(
        matches!(not_offered, Err(AgentError::InvalidAnswer(_))),
        "{not_offered:?}"
    );
    respond(id, Answer::approve()).await.unwrap();
    a.ended(&session, &turn).await;

    let turn = a.prompt(&session, "two").await;
    let (id, offers) = asked(&mut events).await;
    assert_eq!(offers, [test_rule()]);
    let other = Rule {
        tool: "shell".into(),
        prefix: None,
    };
    let not_offered = respond(id.clone(), keep(other, RuleScope::Session)).await;
    assert!(matches!(not_offered, Err(AgentError::InvalidAnswer(_))));
    let answer = keep(test_rule(), RuleScope::Session);
    respond(id.clone(), answer.clone()).await.unwrap();
    respond(id.clone(), answer.clone()).await.unwrap();
    let different = respond(id, Answer::approve()).await;
    assert_eq!(different, Err(AgentError::AlreadyResolved(answer)));
    a.ended(&session, &turn).await;

    // The same command is not asked about again. One that does more still is.
    let turn = a.prompt(&session, "three").await;
    let (id, offers) = asked(&mut events).await;
    assert_eq!(offers, []);
    respond(id, Answer::reject()).await.unwrap();
    a.ended(&session, &turn).await;
    let log = a.log(&session).await;
    check_log(&log);
    let results = results(&log);
    assert_eq!(results.len(), 4);
    assert!(!results[2].is_error && results[3].is_error, "{results:?}");
    assert!(!dir.path().join("work/b.txt").exists());
    // Nothing is kept outside of the log.
    assert_eq!(a.agent.list_rules(None).await.unwrap(), []);
    a.stop().await;

    // After a restart the rule is still there, and another session has none.
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![shell("6", "echo one")]),
        done(),
        Step::Reply(vec![shell("7", "echo one")]),
        done(),
    ]);
    let b = app(dir.path(), llm, approval()).await;
    assert!(!run(&b, &session, "four").await[0].is_error);
    let other = b.session("other").await;
    let mut events = b.agent.subscribe(other.clone(), None).await.unwrap();
    let turn = b.prompt(&other, "five").await;
    let (id, _) = asked(&mut events).await;
    b.agent
        .respond(other.clone(), id, Answer::reject())
        .await
        .unwrap();
    b.ended(&other, &turn).await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_can_be_kept_for_the_directory() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = dir.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let llm = FakeLlm::default();
    let step = |id: &str| Step::Reply(vec![write(id, "a.txt")]);
    let done = || Step::Reply(vec![text("ok")]);
    llm.push([step("1"), done(), step("2"), done(), step("3"), done()]);
    let a = app(dir.path(), llm, approval()).await;
    let work = std::fs::canonicalize(dir.path().join("work")).unwrap();
    let rule = Rule {
        tool: "write_file".into(),
        prefix: None,
    };
    let session = a.session("s").await;
    let mut events = a.agent.subscribe(session.clone(), None).await.unwrap();
    let turn = a.prompt(&session, "one").await;
    let (id, offers) = asked(&mut events).await;
    assert_eq!(offers, std::slice::from_ref(&rule));
    let keep = Answer::Approve {
        remember: Some(Remember {
            rule: rule.clone(),
            scope: RuleScope::Directory,
        }),
    };
    a.agent.respond(session.clone(), id, keep).await.unwrap();
    a.ended(&session, &turn).await;

    let kept = a.agent.list_rules(None).await.unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!((&kept[0].dir, &kept[0].rule), (&work, &rule));
    let of = |dir: &Path| a.agent.list_rules(Some(dir.to_path_buf()));
    // The path of the request can be another spelling of the directory.
    assert_eq!(of(&dir.path().join("work/../work")).await.unwrap(), kept);
    assert_eq!(of(&elsewhere).await.unwrap(), []);

    // A later session of the directory is not asked, and one of another directory is.
    let second = a.session("second").await;
    assert!(!run(&a, &second, "two").await[0].is_error);
    let made = SessionOpts {
        cwd: Some(elsewhere.clone()),
        ..opts()
    };
    let third = a.agent.create_session(made, key("third")).await.unwrap();
    let mut events = a.agent.subscribe(third.clone(), None).await.unwrap();
    let turn = a.prompt(&third, "three").await;
    let (id, _) = asked(&mut events).await;
    a.agent
        .respond(third.clone(), id, Answer::reject())
        .await
        .unwrap();
    a.ended(&third, &turn).await;
    a.stop().await;

    // The file outlives the process. Without the rule the user is asked again.
    let llm = FakeLlm::default();
    llm.push([step("4"), done(), step("5"), done()]);
    let b = app(dir.path(), llm, approval()).await;
    let fourth = b.session("fourth").await;
    assert!(!run(&b, &fourth, "four").await[0].is_error);
    let kept = b.agent.list_rules(Some(work)).await.unwrap();
    b.agent.remove_rule(kept[0].id.clone()).await.unwrap();
    b.agent.remove_rule(kept[0].id.clone()).await.unwrap();
    assert_eq!(b.agent.list_rules(None).await.unwrap(), []);
    let mut events = b.agent.subscribe(fourth.clone(), None).await.unwrap();
    let turn = b.prompt(&fourth, "five").await;
    let (id, _) = asked(&mut events).await;
    b.agent
        .respond(fourth.clone(), id, Answer::reject())
        .await
        .unwrap();
    b.ended(&fourth, &turn).await;
    b.stop().await;
}

fn models() -> Vec<ModelInfo> {
    let model = |id: &str, efforts: &[&str]| ModelInfo {
        id: id.parse().unwrap(),
        context_window: None,
        efforts: efforts.iter().map(|e| Effort(e.to_string())).collect(),
        images: Some(Vec::new()),
    };
    vec![
        model("fake/default", &["low", "high"]),
        model("fake/plain", &[]),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_has_a_reasoning_effort() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    *llm.models.lock().unwrap() = models();
    let (parts, slow) = mpsc::unbounded_channel();
    llm.push([Step::Reply(vec![text("ok")]), Step::Slow(slow)]);
    let a = app(dir.path(), llm.clone(), vec![]).await;
    let effort = |name: &str| Some(Effort(name.to_string()));
    let plain: ModelId = "fake/plain".parse().unwrap();
    let unknown: ModelId = "fake/unknown".parse().unwrap();

    let with = |effort: Option<Effort>, model: Option<ModelId>| SessionOpts {
        effort,
        model,
        ..opts()
    };
    let made = a
        .agent
        .create_session(with(effort("max"), None), key("wrong"));
    assert_eq!(
        made.await,
        Err(AgentError::InvalidEffort(Effort("max".into())))
    );
    let session = a.agent.create_session(with(effort("low"), None), key("s"));
    let session = session.await.unwrap();
    assert_eq!(info(&a, &session).await.effort, effort("low"));
    // The same request again gives the same session, and another effort is a conflict.
    let again = a
        .agent
        .create_session(with(effort("low"), None), key("s"))
        .await;
    assert_eq!(again, Ok(session.clone()));
    let other = a
        .agent
        .create_session(with(effort("high"), None), key("s"))
        .await;
    assert_eq!(other, Err(AgentError::KeyConflict));

    let turn = a.prompt(&session, "one").await;
    a.ended(&session, &turn).await;
    assert_eq!(llm.last_request().effort, effort("low"));

    let set = |model: Option<ModelId>, effort: Option<Effort>| {
        a.agent.set_model(session.clone(), model, effort)
    };
    // A level that the model does not list, and a model that lists none.
    for (model, level) in [
        (None, "max"),
        (Some(plain.clone()), "low"),
        (Some(unknown), "low"),
    ] {
        let refused = set(model, effort(level)).await;
        assert_eq!(
            refused,
            Err(AgentError::InvalidEffort(Effort(level.into())))
        );
    }
    assert_eq!(info(&a, &session).await.effort, effort("low"));
    set(None, effort("high")).await.unwrap();
    let before = info(&a, &session).await.last_seq;
    set(None, effort("high")).await.unwrap();
    assert_eq!(info(&a, &session).await.last_seq, before);

    let turn = a.prompt(&session, "two").await;
    parts.send("x".to_string()).unwrap();
    a.streaming(&session).await;
    assert_eq!(llm.last_request().effort, effort("high"));
    assert_eq!(set(None, None).await, Err(AgentError::SessionBusy));
    drop(parts);
    a.ended(&session, &turn).await;
    set(Some(plain.clone()), None).await.unwrap();
    let changed = SessionEvent::ModelChanged {
        model: Some(plain.clone()),
        effort: None,
    };
    assert_eq!(a.log(&session).await.last(), Some(&changed));
    a.stop().await;

    let b = app(dir.path(), FakeLlm::default(), vec![]).await;
    let after = info(&b, &session).await;
    assert_eq!((after.model, after.effort), (Some(plain), None));
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_reasoning_can_be_read_while_it_comes() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let reasoning = Block::Reasoning {
        data: json!({"opaque": true}),
        summary: "The user says hi.".into(),
    };
    llm.push([
        Step::Think("The user says hi.", vec![reasoning.clone(), text("Hi!")]),
        Step::Retry("the provider is busy", vec![text("Again.")]),
    ]);
    let a = app(dir.path(), llm, vec![]).await;
    let session = a.session("s").await;
    let mut events = a.agent.subscribe(session.clone(), None).await.unwrap();
    find(&mut events, |item| {
        matches!(item, SessionItem::Snapshot(None)).then_some(())
    })
    .await;

    let turn = a.prompt(&session, "hi").await;
    let mut parts = Vec::new();
    while parts.len() < 4 {
        let part = find(&mut events, |item| match item {
            SessionItem::Live(LiveEvent::ReasoningDelta {
                turn: of_turn,
                reply: 0,
                attempt: 0,
                offset,
                text,
            }) if of_turn == turn => Some((offset, text)),
            _ => None,
        });
        parts.push(part.await);
    }
    let expected = [(0, "The "), (4, "user "), (9, "says "), (14, "hi.")];
    assert_eq!(parts, expected.map(|(o, t)| (o, t.to_string())));
    a.ended(&session, &turn).await;
    // The log keeps the readable form with the reply, and each event has its time.
    let mut all = a.agent.subscribe(session.clone(), None).await.unwrap();
    let (at, content) = find(&mut all, |item| match item {
        SessionItem::Durable {
            at,
            event: SessionEvent::AssistantMessage { content, .. },
            ..
        } => Some((at, content)),
        _ => None,
    })
    .await;
    assert_eq!(content, [reasoning, text("Hi!")]);
    assert!(at.0 > 1_700_000_000_000, "{at:?}");

    // A call that starts again says why, and how long it waits.
    let turn = a.prompt(&session, "again").await;
    let retry = find(&mut events, |item| match item {
        SessionItem::Live(LiveEvent::Retrying {
            turn: of_turn,
            attempt,
            error,
            wait_ms,
            ..
        }) if of_turn == turn => Some((attempt, error, wait_ms)),
        _ => None,
    });
    assert_eq!(retry.await, (1, "the provider is busy".to_string(), 1500));
    a.ended(&session, &turn).await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_list_says_how_the_last_turn_ended() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let failure = contract_llm::LlmError::new(contract_llm::LlmErrorKind::Refused, "no");
    llm.push([
        Step::Reply(vec![text("ok")]),
        Step::Fail(failure),
        Step::Hang("x"),
    ]);
    let a = app(dir.path(), llm, vec![]).await;
    let session = a.session("s").await;
    let created = info(&a, &session).await;
    assert_eq!(created.outcome, None);
    assert_eq!(created.active_at, created.updated_at);

    let turn = a.prompt(&session, "one").await;
    a.ended(&session, &turn).await;
    let completed = info(&a, &session).await;
    assert_eq!(completed.outcome, Some(Outcome::Completed));
    assert!(completed.active_at >= created.active_at);
    let turn = a.prompt(&session, "two").await;
    a.ended(&session, &turn).await;
    assert_eq!(info(&a, &session).await.outcome, Some(Outcome::Failed));
    let turn = a.prompt(&session, "three").await;
    a.streaming(&session).await;
    a.agent.cancel(turn.clone()).await.unwrap();
    a.ended(&session, &turn).await;
    let cancelled = info(&a, &session).await;
    assert_eq!(cancelled.outcome, Some(Outcome::Cancelled));
    a.stop().await;

    let b = app(dir.path(), FakeLlm::default(), vec![]).await;
    let after = info(&b, &session).await;
    assert_eq!(after.outcome, Some(Outcome::Cancelled));
    assert_eq!(after.active_at, cancelled.active_at);
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_goes_to_the_provider_table() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let a = app(dir.path(), llm.clone(), vec![]).await;
    let fake = || ProviderId::new("fake");
    let providers = a.agent.list_providers().await.unwrap();
    assert_eq!(providers.len(), 1);
    assert_eq!(
        (providers[0].id.clone(), providers[0].key),
        (fake(), KeySource::None)
    );

    let key = Secret::new("sk-test");
    a.agent.set_api_key(fake(), Some(key)).await.unwrap();
    assert_eq!(
        a.agent.list_providers().await.unwrap()[0].key,
        KeySource::File
    );
    a.agent.set_api_key(fake(), None).await.unwrap();
    let keys = llm.keys.lock().unwrap().clone();
    let expected = [("fake", Some("sk-test")), ("fake", None)];
    assert_eq!(
        keys,
        expected.map(|(p, k)| (p.to_string(), k.map(str::to_string)))
    );

    let other = a.agent.set_api_key(ProviderId::new("other"), None).await;
    assert!(matches!(other, Err(AgentError::Refused(_))), "{other:?}");
    a.stop().await;
}
