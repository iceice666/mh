//! Every row of the table "呼叫語意" in `plans/agent.md`.

mod common;

use std::sync::Arc;

use common::{App, FakeLlm, PromptNow, Step, app, check_log, input, key, opts, plugin, soon, text};
use contract_agent::{
    AgentDef, AgentError, AgentId, AgentRegistry, Answer, ApprovalRequest, Approvals,
    MAX_INPUT_BYTES, MAX_PAGE, ParentTurn, SessionEvent, SessionItem, SessionOpts, SessionState,
    ToolCall, ToolFilter, TurnId,
};
use contract_session::{SessionId, ToolCallId};
use mh_core::{Manifest, Plugin};
use serde_json::json;
use tokio::sync::mpsc;

async fn start(steps: impl IntoIterator<Item = Step>) -> (tempfile::TempDir, App) {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push(steps);
    let app = app(dir.path(), llm, vec![]).await;
    (dir, app)
}

fn say(what: &str) -> Step {
    Step::Reply(vec![text(what)])
}

#[tokio::test(flavor = "multi_thread")]
async fn create_session_with_a_known_key() {
    let (dir, a) = start([]).await;
    let first = a.session("k").await;
    assert_eq!(a.session("k").await, first);
    assert_ne!(a.session("other").await, first);
    // Two at the same time make one session.
    let (x, y) = tokio::join!(a.session("both"), a.session("both"));
    assert_eq!(x, y);

    let elsewhere = SessionOpts {
        cwd: Some(dir.path().to_path_buf()),
        ..opts()
    };
    let other_model = SessionOpts {
        model: Some("p/m".parse().unwrap()),
        ..opts()
    };
    let default_by_name = SessionOpts {
        cwd: Some(dir.path().join("work")),
        ..opts()
    };
    for different in [&elsewhere, &other_model, &default_by_name] {
        let error = a.agent.create_session(different.clone(), key("k")).await;
        assert_eq!(error, Err(AgentError::KeyConflict));
    }
    let second = a.agent.create_session(elsewhere.clone(), key("e")).await;
    // `~` is the home of the agent, and the same request again is still the same.
    let at_home = SessionOpts {
        cwd: Some("~".into()),
        ..opts()
    };
    let home = a.agent.create_session(at_home.clone(), key("h")).await;
    assert_eq!(a.agent.create_session(at_home, key("h")).await, home);
    let page = a.agent.list_sessions(None, 10).await.unwrap();
    let home = page.sessions.iter().find(|s| Ok(&s.id) == home.as_ref());
    let expected = std::fs::canonicalize(std::env::home_dir().unwrap()).unwrap();
    assert_eq!(home.unwrap().cwd, expected);
    a.stop().await;

    // The key is in the log.
    let b = app(dir.path(), FakeLlm::default(), vec![]).await;
    assert_eq!(b.session("k").await, first);
    let again = b.agent.create_session(elsewhere, key("e")).await;
    assert_eq!(again, second);
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn prompt_with_a_known_key() {
    let (dir, a) = start([Step::Hang("x"), say("two")]).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "k").await;
    a.streaming(&session).await;
    // While it runs.
    assert_eq!(a.prompt(&session, "k").await, turn);
    let conflict = a
        .agent
        .prompt_now(session.clone(), input("different"), key("k"));
    assert_eq!(conflict.await, Err(AgentError::KeyConflict));
    a.agent.cancel(turn.clone()).await.unwrap();
    a.ended(&session, &turn).await;
    // After it.
    assert_eq!(a.prompt(&session, "k").await, turn);
    // The key counts only in its own session.
    let other = a.session("t").await;
    let second = a.prompt(&other, "k").await;
    assert_ne!(second, turn);
    a.ended(&other, &second).await;
    a.stop().await;

    let b = app(dir.path(), FakeLlm::default(), vec![]).await;
    assert_eq!(b.prompt(&session, "k").await, turn);
    let conflict = b
        .agent
        .prompt_now(session.clone(), input("different"), key("k"));
    assert_eq!(conflict.await, Err(AgentError::KeyConflict));
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_running_session_is_busy() {
    let (_dir, a) = start([Step::Hang("x"), say("done")]).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "one").await;
    a.streaming(&session).await;
    let model = Some("p/m".parse().unwrap());
    let second = a
        .agent
        .prompt_now(session.clone(), input("two"), key("two"));
    assert_eq!(second.await, Err(AgentError::SessionBusy));
    let change = a.agent.set_model(session.clone(), model.clone(), None);
    assert_eq!(change.await, Err(AgentError::SessionBusy));
    let page = a.agent.list_sessions(None, 10).await.unwrap();
    assert_eq!(page.sessions[0].state, SessionState::Running);

    a.agent.cancel(turn.clone()).await.unwrap();
    a.ended(&session, &turn).await;
    // Whoever sees `TurnEnded` can go on at once.
    let change = a.agent.set_model(session.clone(), model.clone(), None);
    change.await.unwrap();
    let turn = a.prompt(&session, "two").await;
    a.ended(&session, &turn).await;
    assert_eq!(a.llm.last_request().model.to_string(), "p/m");
    a.stop().await;
}

/// Registers the agent `extra`.
fn extra_agent() -> Arc<dyn Plugin> {
    let manifest = Manifest::new("extra").requires::<dyn AgentRegistry>();
    plugin(manifest, |ctx| async move {
        let registry = ctx.require::<dyn AgentRegistry>()?;
        let def = AgentDef {
            id: AgentId::new("extra"),
            description: String::new(),
            system_prompt: "extra".into(),
            model: Some("p/extra".parse()?),
            tools: ToolFilter::Only(vec!["read_file".into()]),
        };
        registry.register(&ctx, def)?;
        Ok(())
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn prompt_without_the_agent_definition() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([Step::Hang("x"), say("done")]);
    let a = app(dir.path(), llm, vec![extra_agent()]).await;
    let extra = SessionOpts {
        agent: AgentId::new("extra"),
        ..opts()
    };
    let made = a.agent.create_session(extra.clone(), key("s")).await;
    let session = made.unwrap();
    let turn = a.prompt(&session, "one").await;
    a.streaming(&session).await;
    let request = a.llm.last_request();
    assert_eq!(request.model.to_string(), "p/extra");
    assert_eq!(request.system, "extra");
    let tools: Vec<_> = request.tools.iter().map(|tool| &tool.name).collect();
    assert_eq!(tools, ["read_file"]);

    // Its running turn is cancelled when the definition goes away.
    a.runtime.disable("extra").await.unwrap();
    let outcome = format!("{:?}", a.ended(&session, &turn).await);
    assert!(outcome.contains("Cancelled"), "{outcome}");

    let before = a.log(&session).await;
    let prompt = a
        .agent
        .prompt_now(session.clone(), input("two"), key("two"));
    let unavailable = AgentError::AgentUnavailable(AgentId::new("extra"));
    assert_eq!(prompt.await, Err(unavailable.clone()));
    assert_eq!(a.log(&session).await, before);
    let create = a.agent.create_session(extra, key("t")).await;
    assert_eq!(create, Err(unavailable));
    let page = a.agent.list_sessions(None, 10).await.unwrap();
    assert_eq!(page.sessions[0].id, session);

    a.runtime.enable("extra").await.unwrap();
    let turn = a.prompt(&session, "two").await;
    a.ended(&session, &turn).await;
    check_log(&a.log(&session).await);
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_child_session_ends_with_the_turn_that_opened_it() {
    let (dir, a) = start([Step::Hang("parent"), Step::Hang("child")]).await;
    let parent = a.session("parent").await;
    let turn = a.prompt(&parent, "p").await;
    a.streaming(&parent).await;
    let of = |session: &SessionId, turn: &TurnId| SessionOpts {
        parent: Some(ParentTurn {
            session: session.clone(),
            turn: turn.clone(),
        }),
        ..opts()
    };
    let make = |name: &'static str| a.agent.create_session(of(&parent, &turn), key(name));
    let child = make("child").await.unwrap();
    let unused = make("unused").await.unwrap();
    assert_eq!(make("child").await.unwrap(), child);
    // Whoever hears of a child from its parent can use it at once.
    let mut events = a.agent.subscribe(parent.clone(), None).await.unwrap();
    for name in ["c1", "c2", "c3", "c4"] {
        let hear = async {
            let known = [&child, &unused];
            let heard = common::find(&mut events, |item| match item {
                SessionItem::Durable {
                    event: SessionEvent::ChildSessionStarted { session, .. },
                    ..
                } if !known.contains(&&session) => Some(session),
                _ => None,
            });
            let heard = heard.await;
            assert!(a.agent.subscribe(heard.clone(), None).await.is_ok());
            heard
        };
        let (made, heard) = tokio::join!(make(name), hear);
        assert_eq!(made.unwrap(), heard);
    }
    let child_turn = a.prompt(&child, "c").await;
    a.streaming(&child).await;

    a.agent.cancel(turn.clone()).await.unwrap();
    a.ended(&parent, &turn).await;
    // The child ended before the parent, so its end is there without waiting.
    let child_log = a.log(&child).await;
    check_log(&child_log);
    let last = child_log.last();
    let is_end =
        |e: &SessionEvent| matches!(e, SessionEvent::TurnEnded { turn, .. } if *turn == child_turn);
    assert!(last.is_some_and(is_end), "{last:?}");
    let parent_log = a.log(&parent).await;
    check_log(&parent_log);
    let ends = parent_log.iter().filter_map(|event| match event {
        SessionEvent::ChildSessionEnded { session, outcome } => {
            Some((session.clone(), format!("{outcome:?}")))
        }
        _ => None,
    });
    let ends: Vec<_> = ends.collect();
    assert_eq!(ends[0].0, child);
    assert!(ends[0].1.contains("Cancelled"), "{ends:?}");
    assert_eq!(ends[1], (unused.clone(), "Unused".to_string()));

    for session in [&child, &unused] {
        let prompt = a.agent.prompt_now(session.clone(), input("x"), key("x"));
        assert_eq!(prompt.await, Err(AgentError::SessionClosed));
    }
    assert_eq!(make("late").await, Err(AgentError::SessionClosed));
    let nowhere = of(&parent, &TurnId::new("nope"));
    let missing = a.agent.create_session(nowhere, key("n")).await;
    assert!(matches!(missing, Err(AgentError::NotFound(_))));
    a.stop().await;

    let b = app(dir.path(), FakeLlm::default(), vec![]).await;
    let prompt = b.agent.prompt_now(child.clone(), input("x"), key("x"));
    assert_eq!(prompt.await, Err(AgentError::SessionClosed));
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_input_that_is_too_large() {
    let (_dir, a) = start([say("ok")]).await;
    let session = a.session("s").await;
    let large = "x".repeat(MAX_INPUT_BYTES + 1);
    let prompt = a.agent.prompt_now(session.clone(), input(&large), key("k"));
    assert_eq!(prompt.await, Err(AgentError::TooLarge));
    assert_eq!(a.log(&session).await.len(), 1);
    let largest = input(&large[1..]);
    let turn = a.agent.prompt_now(session.clone(), largest, key("k")).await;
    a.ended(&session, &turn.unwrap()).await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn answers_to_an_approval_request() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([Step::Hang("x")]);
    // A plugin that calls `Approvals::request` itself.
    let (ask, asked) = mpsc::unbounded_channel::<ApprovalRequest>();
    let (send, mut answers) = mpsc::unbounded_channel();
    let asked = Arc::new(tokio::sync::Mutex::new(asked));
    let asker = plugin(
        Manifest::new("asker").requires::<dyn Approvals>(),
        move |ctx| {
            let (asked, send) = (asked.clone(), send.clone());
            async move {
                let approvals = ctx.require::<dyn Approvals>()?;
                let ctx_ = ctx.clone();
                ctx.spawn(async move {
                    while let Some(request) = asked.lock().await.recv().await {
                        let (approvals, send) = (approvals.clone(), send.clone());
                        let one = async move {
                            let _ = send.send(approvals.request(request).await);
                        };
                        ctx_.spawn(one).unwrap();
                    }
                })?;
                Ok(())
            }
        },
    );
    let a = app(dir.path(), llm, vec![asker]).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "p").await;
    a.streaming(&session).await;
    let request = ApprovalRequest {
        session: session.clone(),
        turn: turn.clone(),
        call: ToolCall {
            id: ToolCallId::new("c"),
            name: "write_file".into(),
            arguments: json!({"path": "x"}),
        },
        parent: None,
        offers: Vec::new(),
    };
    let ids = async |n: usize| {
        soon(async {
            loop {
                let log = a.log(&session).await;
                let ids: Vec<_> = log
                    .iter()
                    .filter_map(|event| match event {
                        SessionEvent::ApprovalRequested { approval, .. } => Some(approval.clone()),
                        _ => None,
                    })
                    .collect();
                if ids.len() == n {
                    return ids;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
    };
    let respond = |id, answer| a.agent.respond(session.clone(), id, answer);

    ask.send(request.clone()).unwrap();
    let id = ids(1).await.remove(0);
    soon(async {
        while a.agent.list_sessions(None, 1).await.unwrap().sessions[0].state
            != SessionState::WaitingApproval
        {
            tokio::task::yield_now().await;
        }
    })
    .await;
    respond(id.clone(), Answer::approve()).await.unwrap();
    assert_eq!(soon(answers.recv()).await, Some(Ok(Answer::approve())));
    respond(id.clone(), Answer::approve()).await.unwrap();
    let different = respond(id.clone(), Answer::reject()).await;
    let resolved = Err(AgentError::AlreadyResolved(Answer::approve()));
    assert_eq!(different, resolved);
    let unknown = respond(contract_agent::ApprovalId::new("?"), Answer::approve()).await;
    assert!(matches!(unknown, Err(AgentError::NotFound(_))));

    // The end of the turn is not an answer for who asked, but the log gets one.
    ask.send(request.clone()).unwrap();
    let second = ids(2).await.remove(1);
    a.agent.cancel(turn.clone()).await.unwrap();
    a.ended(&session, &turn).await;
    let answer = soon(answers.recv()).await.unwrap();
    assert!(matches!(answer, Err(AgentError::Internal(_))), "{answer:?}");
    check_log(&a.log(&session).await);
    respond(second.clone(), Answer::reject()).await.unwrap();
    let late = respond(second, Answer::approve()).await;
    assert_eq!(late, Err(AgentError::AlreadyResolved(Answer::reject())));
    // No request without a running turn.
    ask.send(request).unwrap();
    let answer = soon(answers.recv()).await.unwrap();
    assert!(matches!(answer, Err(AgentError::NotFound(_))), "{answer:?}");
    a.stop().await;

    // The answers are in the log.
    let b = app(dir.path(), FakeLlm::default(), vec![]).await;
    let again = b.agent.respond(session.clone(), id, Answer::reject()).await;
    assert_eq!(again, resolved);
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_a_turn_that_has_ended() {
    let (dir, a) = start([say("ok")]).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "p").await;
    a.ended(&session, &turn).await;
    a.agent.cancel(turn.clone()).await.unwrap();
    let unknown = a.agent.cancel(TurnId::new("?")).await;
    assert!(matches!(unknown, Err(AgentError::NotFound(_))));
    a.stop().await;
    let b = app(dir.path(), FakeLlm::default(), vec![]).await;
    b.agent.cancel(turn).await.unwrap();
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sessions_come_in_pages() {
    let (_dir, a) = start([say("ok")]).await;
    let mut made = Vec::new();
    for i in 0..5 {
        made.push(a.session(&i.to_string()).await);
    }
    // The first one becomes the newest.
    tokio::time::sleep(std::time::Duration::from_millis(3)).await;
    let turn = a.prompt(&made[0], "  hello\nworld").await;
    a.ended(&made[0], &turn).await;

    let mut seen = Vec::new();
    let mut after = None;
    loop {
        let page = a.agent.list_sessions(after, 2).await.unwrap();
        assert!(page.sessions.len() <= 2);
        seen.extend(page.sessions);
        match page.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    let ids: Vec<_> = seen.iter().map(|info| info.id.clone()).collect();
    assert_eq!(ids[0], made[0]);
    let rest: Vec<_> = made[1..].iter().rev().cloned().collect();
    assert_eq!(ids[1..], rest);
    assert_eq!(seen[0].title, "hello world");

    // A page has a largest size.
    for i in made.len()..=MAX_PAGE as usize {
        a.session(&i.to_string()).await;
    }
    let page = a.agent.list_sessions(None, 1000).await.unwrap();
    assert_eq!(page.sessions.len(), MAX_PAGE as usize);
    let last = a.agent.list_sessions(page.next, 1000).await.unwrap();
    assert_eq!((last.sessions.len(), last.next), (1, None));
    assert_eq!(seen[0].model.as_ref().unwrap().to_string(), "fake/default");
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cursor_that_is_ahead() {
    let (_dir, a) = start([]).await;
    let session = a.session("s").await;
    let ahead = a.agent.subscribe(session.clone(), Some(2)).await;
    assert_eq!(ahead.err(), Some(AgentError::CursorAhead));
    assert!(a.agent.subscribe(session, Some(1)).await.is_ok());
    let unknown = a.agent.subscribe(SessionId::new("?"), None).await;
    assert!(matches!(unknown.err(), Some(AgentError::NotFound(_))));
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn directories_to_choose_from() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    let (dir, a) = start([]).await;
    let root = std::fs::canonicalize(dir.path()).unwrap().join("root");
    for name in ["b", "A", ".hidden", "c/d", "closed"] {
        std::fs::create_dir_all(root.join(name)).unwrap();
    }
    std::fs::write(root.join("file"), "").unwrap();
    symlink(root.join("c"), root.join("link")).unwrap();
    symlink(root.join("nowhere"), root.join("broken")).unwrap();
    let list = |path: std::path::PathBuf| a.agent.list_directories(Some(path));
    let listing = list(root.clone()).await.unwrap();
    assert_eq!(listing.path, root);
    assert_eq!(listing.parent.as_deref(), root.parent());
    assert_eq!(listing.names, [".hidden", "A", "b", "c", "closed", "link"]);
    assert!(!listing.is_cut);
    assert_eq!(list(root.join("link")).await.unwrap().path, root.join("c"));
    assert_eq!(list("/".into()).await.unwrap().parent, None);
    let home = std::fs::canonicalize(std::env::home_dir().unwrap()).unwrap();
    assert_eq!(list("~".into()).await.unwrap().path, home);
    let default = a.agent.list_directories(None).await.unwrap().path;
    assert!(default.ends_with("work"), "{default:?}");

    let closed = root.join("closed");
    let mode = std::fs::Permissions::from_mode;
    std::fs::set_permissions(&closed, mode(0o000)).unwrap();
    // Root can read everything.
    if std::fs::read_dir(&closed).is_err() {
        let error = list(closed.clone()).await;
        assert!(matches!(error, Err(AgentError::InvalidCwd(_))), "{error:?}");
    }
    std::fs::set_permissions(&closed, mode(0o700)).unwrap();
    for path in [root.join("file"), root.join("nope"), "b".into()] {
        let error = list(path).await;
        assert!(matches!(error, Err(AgentError::InvalidCwd(_))), "{error:?}");
    }
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_that_cannot_work() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm {
        no_default_model: true,
        ..FakeLlm::default()
    };
    let a = app(dir.path(), llm, vec![]).await;
    let session = a.session("s").await;
    let prompt = a.agent.prompt_now(session.clone(), input("x"), key("x"));
    assert_eq!(prompt.await, Err(AgentError::NoModel));
    assert_eq!(a.log(&session).await.len(), 1);
    std::fs::write(dir.path().join("file"), "").unwrap();
    for cwd in [
        dir.path().join("nope"),
        dir.path().join("file"),
        "relative".into(),
        "~/there is no such directory".into(),
    ] {
        let opts = SessionOpts {
            cwd: Some(cwd),
            ..opts()
        };
        let made = a.agent.create_session(opts, key("c")).await;
        assert!(matches!(made, Err(AgentError::InvalidCwd(_))), "{made:?}");
    }
    a.stop().await;
}
