//! Inputs that the user sends while a turn runs.

mod common;

use std::sync::Arc;

use common::{App, FakeLlm, Step, app, call, check_log, find, input, key, plugin, soon, text};
use contract_agent::{
    AgentError, Message, Prompted, QueueKind, QueuedId, SessionEvent, SessionId, SessionItem,
    SessionState, TurnId, TurnOutcome, UnqueueReason, UserInput, WhenBusy,
};
use contract_session::{NewEvent, SessionStore};
use contract_tools::{Effect, ToolCall, ToolCx, ToolDef, ToolOutput, ToolRegistry};
use futures_util::StreamExt as _;
use mh_core::{Manifest, Plugin};
use serde_json::json;
use tokio::sync::{Notify, mpsc};

fn queued(prompted: Prompted) -> QueuedId {
    match prompted {
        Prompted::Queued(queued) => queued,
        Prompted::Turn(turn) => panic!("the input started the turn {turn}"),
    }
}

/// Waits for the end of the turn number `count` of the session, and returns the log.
async fn after_turns(a: &App, session: &SessionId, count: usize) -> Vec<SessionEvent> {
    let mut events = a.agent.subscribe(session.clone(), None).await.unwrap();
    let mut log = Vec::new();
    let mut ended = 0;
    soon(async {
        while ended < count {
            if let SessionItem::Durable { event, .. } = events.next().await.unwrap() {
                ended += usize::from(matches!(event, SessionEvent::TurnEnded { .. }));
                log.push(event);
            }
        }
    })
    .await;
    log
}

/// The log without what is the same in every test: who said what, and where turns
/// begin and end.
fn outline(log: &[SessionEvent]) -> Vec<String> {
    let line = |event: &SessionEvent| match event {
        SessionEvent::UserMessage { input, queued } => Some(match queued {
            Some(_) => format!("user from the queue: {}", input.text),
            None => format!("user: {}", input.text),
        }),
        SessionEvent::TurnStarted { key, .. } => Some(format!("start {}", key.0)),
        SessionEvent::AssistantMessage { .. } => Some("reply".to_string()),
        SessionEvent::ToolResult { .. } => Some("result".to_string()),
        SessionEvent::InputQueued { input, how, .. } => Some(match how {
            QueueKind::Queue => format!("queue: {}", input.text),
            QueueKind::Steer => format!("steer: {}", input.text),
        }),
        SessionEvent::InputUnqueued { reason, .. } => Some(match reason {
            UnqueueReason::User => "taken back".to_string(),
            UnqueueReason::TurnStopped => "given back".to_string(),
        }),
        SessionEvent::TurnEnded { outcome, .. } => Some(match outcome {
            TurnOutcome::Completed => "end".to_string(),
            TurnOutcome::Cancelled { .. } => "cancelled".to_string(),
            TurnOutcome::Failed { .. } => "failed".to_string(),
        }),
        _ => None,
    };
    log.iter().filter_map(line).collect()
}

fn turns(log: &[SessionEvent]) -> Vec<TurnId> {
    let started = |event: &SessionEvent| match event {
        SessionEvent::TurnStarted { turn, .. } => Some(turn.clone()),
        _ => None,
    };
    log.iter().filter_map(started).collect()
}

/// What the model got as the messages of the user, in its last call.
fn said(llm: &FakeLlm) -> Vec<String> {
    let user = |message: &Message| match message {
        Message::User { text } => Some(text.clone()),
        _ => None,
    };
    llm.last_request()
        .messages
        .iter()
        .filter_map(user)
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_input_waits_for_the_turn() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let (parts, slow) = mpsc::unbounded_channel();
    let reply = |text_of: &str| Step::Reply(vec![text(text_of)]);
    llm.push([Step::Slow(slow), reply("second"), reply("third")]);
    let a = app(dir.path(), llm.clone(), vec![]).await;
    let session = a.session("s").await;

    // No turn runs, so every way starts one.
    let first = a.queue(&session, "one", WhenBusy::Queue).await;
    let Prompted::Turn(first) = first else {
        panic!("{first:?}");
    };
    parts.send("first".to_string()).unwrap();
    a.streaming(&session).await;

    let two = queued(a.queue(&session, "two", WhenBusy::Queue).await);
    let three = queued(a.queue(&session, "three", WhenBusy::Queue).await);
    assert_ne!(two, three);
    // The same request again changes nothing.
    assert_eq!(queued(a.queue(&session, "two", WhenBusy::Queue).await), two);
    let prompt = |text_of: &str, name: &str, busy| {
        let agent = a.agent.clone();
        let (session, input, key) = (session.clone(), input(text_of), key(name));
        async move { agent.prompt(session, input, key, busy).await }
    };
    let other = prompt("another text", "two", WhenBusy::Queue).await;
    assert_eq!(other, Err(AgentError::KeyConflict));
    let rejected = prompt("four", "four", WhenBusy::Reject).await;
    assert_eq!(rejected, Err(AgentError::SessionBusy));
    assert_eq!(
        prompt("one", "one", WhenBusy::Queue).await,
        Ok(Prompted::Turn(first))
    );

    // Each input starts a turn of its own, in the order in which they came.
    drop(parts);
    let log = after_turns(&a, &session, 3).await;
    check_log(&log);
    let expected = [
        "user: one",
        "start one",
        "queue: two",
        "queue: three",
        "reply",
        "end",
        "user from the queue: two",
        "start two",
        "reply",
        "end",
        "user from the queue: three",
        "start three",
        "reply",
        "end",
    ];
    assert_eq!(outline(&log), expected);
    assert_eq!(said(&llm), ["one", "two", "three"]);
    let turns = turns(&log);
    // The key of an input names the turn that it started, also after a restart.
    let again = async |app: &App| {
        let again = app
            .agent
            .prompt(session.clone(), input("two"), key("two"), WhenBusy::Queue);
        assert_eq!(again.await, Ok(Prompted::Turn(turns[1].clone())));
    };
    again(&a).await;
    a.stop().await;
    let b = app(dir.path(), FakeLlm::default(), vec![]).await;
    again(&b).await;
    b.stop().await;
}

/// A tool that tells the test when it runs, and ends when the test says so.
struct Gate {
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

fn gate() -> (Arc<dyn Plugin>, Gate) {
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let gate = Gate {
        entered: entered.clone(),
        release: release.clone(),
    };
    let manifest = Manifest::new("gate").requires::<dyn ToolRegistry>();
    let tool = plugin(manifest, move |ctx| {
        let (entered, release) = (entered.clone(), release.clone());
        async move {
            let run = ctx.callback(move |_: (ToolCall, ToolCx)| {
                let (entered, release) = (entered.clone(), release.clone());
                async move {
                    entered.notify_one();
                    release.notified().await;
                    ToolOutput::ok("waited")
                }
            });
            let tool = ToolDef {
                name: "wait".into(),
                description: String::new(),
                parameters: json!({"type": "object"}),
                effect: Effect::None,
                run,
            };
            ctx.require::<dyn ToolRegistry>()?.register(&ctx, tool)?;
            Ok(())
        }
    });
    (tool, gate)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_steer_goes_into_the_running_turn() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![call("1", "wait", json!({}))]),
        Step::Reply(vec![text("I changed course.")]),
        Step::Reply(vec![text("And the next.")]),
    ]);
    let (tool, gate) = gate();
    let a = app(dir.path(), llm.clone(), vec![tool]).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "one").await;
    soon(gate.entered.notified()).await;

    // The tool still runs. Nothing stops it.
    let later = queued(a.queue(&session, "later", WhenBusy::Queue).await);
    let steer = queued(a.queue(&session, "not like this", WhenBusy::Steer).await);
    assert_eq!(llm.requests.lock().unwrap().len(), 1);
    gate.release.notify_one();

    let log = after_turns(&a, &session, 2).await;
    check_log(&log);
    let expected = [
        "user: one",
        "start one",
        "reply",
        "queue: later",
        "steer: not like this",
        "result",
        // Before the next call of the model, and only the steer.
        "user from the queue: not like this",
        "reply",
        "end",
        "user from the queue: later",
        "start later",
        "reply",
        "end",
    ];
    assert_eq!(outline(&log), expected);
    let second = llm.requests.lock().unwrap()[1].messages.clone();
    let last = second.last().unwrap();
    assert!(
        matches!(last, Message::User { text } if text == "not like this"),
        "{last:?}"
    );
    let names = |log: &[SessionEvent]| -> Vec<QueuedId> {
        let from_queue = |event: &SessionEvent| match event {
            SessionEvent::UserMessage { queued, .. } => queued.clone(),
            _ => None,
        };
        log.iter().filter_map(from_queue).collect()
    };
    assert_eq!(names(&log), [steer, later]);

    // The key of the steer names the turn that it went into, also after a restart,
    // when only the log knows it.
    let again = async |app: &App| {
        let again = |text_of: &str| {
            let text_of = input(text_of);
            app.agent.prompt(
                session.clone(),
                text_of,
                key("not like this"),
                WhenBusy::Steer,
            )
        };
        assert_eq!(
            again("not like this").await,
            Ok(Prompted::Turn(turn.clone()))
        );
        assert_eq!(again("something else").await, Err(AgentError::KeyConflict));
    };
    again(&a).await;
    a.stop().await;
    let b = app(dir.path(), FakeLlm::default(), vec![]).await;
    again(&b).await;
    b.stop().await;
}

/// The model was already done. So the steer is like any other input that waits.
#[tokio::test(flavor = "multi_thread")]
async fn a_steer_that_comes_too_late_starts_the_next_turn() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let (parts, slow) = mpsc::unbounded_channel();
    llm.push([Step::Slow(slow), Step::Reply(vec![text("ok")])]);
    let a = app(dir.path(), llm.clone(), vec![]).await;
    let session = a.session("s").await;
    a.prompt(&session, "one").await;
    parts.send("almost done".to_string()).unwrap();
    a.streaming(&session).await;
    queued(a.queue(&session, "wait, also this", WhenBusy::Steer).await);
    drop(parts);

    let log = after_turns(&a, &session, 2).await;
    check_log(&log);
    let expected = [
        "user: one",
        "start one",
        "steer: wait, also this",
        "reply",
        "end",
        "user from the queue: wait, also this",
        "start wait, also this",
        "reply",
        "end",
    ];
    assert_eq!(outline(&log), expected);
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_turn_gives_the_inputs_back() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([Step::Hang("x"), Step::Reply(vec![text("ok")])]);
    let a = app(dir.path(), llm.clone(), vec![]).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "one").await;
    a.streaming(&session).await;
    queued(a.queue(&session, "two", WhenBusy::Queue).await);
    queued(a.queue(&session, "three", WhenBusy::Steer).await);
    a.agent.cancel(turn.clone()).await.unwrap();
    assert!(matches!(
        a.ended(&session, &turn).await,
        TurnOutcome::Cancelled { .. }
    ));

    let log = a.log(&session).await;
    check_log(&log);
    let tail: Vec<String> = outline(&log).split_off(2);
    let expected = [
        "queue: two",
        "steer: three",
        "reply",
        "given back",
        "given back",
        "cancelled",
    ];
    assert_eq!(tail, expected);
    // Nothing started a turn, and the user decides whether to send them again.
    let info = a
        .agent
        .list_sessions(None, 10)
        .await
        .unwrap()
        .sessions
        .remove(0);
    assert_eq!(info.state, SessionState::Idle);
    assert_eq!(llm.requests.lock().unwrap().len(), 1);
    let again = async |app: &App| {
        for name in ["two", "three"] {
            let again = app
                .agent
                .prompt(session.clone(), input(name), key(name), WhenBusy::Queue);
            assert_eq!(again.await, Err(AgentError::Unqueued), "{name}");
        }
    };
    again(&a).await;
    a.stop().await;
    let b = app(dir.path(), FakeLlm::default(), vec![]).await;
    again(&b).await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_user_can_take_an_input_back() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let (parts, slow) = mpsc::unbounded_channel();
    llm.push([Step::Slow(slow), Step::Reply(vec![text("ok")])]);
    let a = app(dir.path(), llm.clone(), vec![]).await;
    let session = a.session("s").await;
    a.prompt(&session, "one").await;
    parts.send("x".to_string()).unwrap();
    a.streaming(&session).await;
    let two = queued(a.queue(&session, "two", WhenBusy::Queue).await);
    queued(a.queue(&session, "three", WhenBusy::Queue).await);

    let unqueue = |queued: QueuedId| a.agent.unqueue(session.clone(), queued);
    unqueue(two.clone()).await.unwrap();
    // Twice, and for something that never waited, is not an error.
    unqueue(two).await.unwrap();
    unqueue(QueuedId::new("never")).await.unwrap();
    let again = a
        .agent
        .prompt(session.clone(), input("two"), key("two"), WhenBusy::Queue);
    assert_eq!(again.await, Err(AgentError::Unqueued));

    // No more than 32 wait. The one that was taken back does not count.
    for n in 0..31 {
        queued(
            a.queue(&session, &format!("more {n}"), WhenBusy::Queue)
                .await,
        );
    }
    let full = a
        .agent
        .prompt(session.clone(), input("x"), key("x"), WhenBusy::Steer);
    assert_eq!(full.await, Err(AgentError::QueueFull));
    let before = a.log(&session).await.len();
    for n in 0..31 {
        let waiting = a.log(&session).await;
        let id = waiting.iter().find_map(|event| match event {
            SessionEvent::InputQueued { queued, input, .. }
                if input.text == format!("more {n}") =>
            {
                Some(queued.clone())
            }
            _ => None,
        });
        unqueue(id.unwrap()).await.unwrap();
    }
    assert_eq!(a.log(&session).await.len(), before + 31);

    drop(parts);
    let log = after_turns(&a, &session, 2).await;
    check_log(&log);
    assert_eq!(said(&llm), ["one", "three"]);
    a.stop().await;
}

/// The process died in a turn. One steer had gone into the turn already, and two inputs
/// still waited.
#[tokio::test(flavor = "multi_thread")]
async fn a_crash_gives_the_inputs_back() {
    let dir = tempfile::tempdir().unwrap();
    let a = app(dir.path(), FakeLlm::default(), vec![]).await;
    let session = a.session("s").await;
    let turn = TurnId::new("dead");
    let user = |text_of: &str, queued: Option<&str>| SessionEvent::UserMessage {
        input: UserInput {
            text: text_of.into(),
        },
        queued: queued.map(QueuedId::new),
    };
    let waits = |id: &str, how| SessionEvent::InputQueued {
        queued: QueuedId::new(id),
        input: UserInput { text: id.into() },
        key: key(id),
        how,
    };
    let events = [
        user("x", None),
        SessionEvent::TurnStarted {
            turn: turn.clone(),
            key: key("dead"),
        },
        waits("in", QueueKind::Steer),
        user("in", Some("in")),
        waits("later", QueueKind::Queue),
        waits("late", QueueKind::Steer),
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
    let tail = outline(&log).split_off(4);
    assert_eq!(
        tail,
        [
            "queue: later",
            "steer: late",
            "given back",
            "given back",
            "failed"
        ]
    );
    let again = |name: &str| {
        let (text_of, key) = (input(name), key(name));
        b.agent
            .prompt(session.clone(), text_of, key, WhenBusy::Queue)
    };
    assert_eq!(again("in").await, Ok(Prompted::Turn(turn)));
    assert_eq!(again("later").await, Err(AgentError::Unqueued));
    assert_eq!(again("late").await, Err(AgentError::Unqueued));
    // The session can be used again.
    let Ok(Prompted::Turn(next)) = again("go on").await else {
        panic!("no turn started");
    };
    assert_eq!(b.ended(&session, &next).await, TurnOutcome::Completed);
    b.stop().await;
}

/// The subscription sees the events of a turn that the queue started, like any other.
#[tokio::test(flavor = "multi_thread")]
async fn a_subscriber_follows_into_the_next_turn() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let (parts, slow) = mpsc::unbounded_channel();
    let (more, second) = mpsc::unbounded_channel();
    llm.push([Step::Slow(slow), Step::Slow(second)]);
    let a = app(dir.path(), llm, vec![]).await;
    let session = a.session("s").await;
    let first = a.prompt(&session, "one").await;
    parts.send("x".to_string()).unwrap();
    a.streaming(&session).await;
    let mut events = a.agent.subscribe(session.clone(), None).await.unwrap();
    queued(a.queue(&session, "two", WhenBusy::Queue).await);
    drop(parts);
    let next = find(&mut events, |item| match item {
        SessionItem::Durable {
            event: SessionEvent::TurnStarted { turn, .. },
            ..
        } if turn != first => Some(turn),
        _ => None,
    })
    .await;
    more.send("live".to_string()).unwrap();
    let live = find(&mut events, |item| match item {
        SessionItem::Live(contract_agent::LiveEvent::AssistantDelta { turn, text, .. }) => {
            Some((turn, text))
        }
        _ => None,
    })
    .await;
    assert_eq!(live, (next.clone(), "live".to_string()));
    drop(more);
    assert_eq!(a.ended(&session, &next).await, TurnOutcome::Completed);
    a.stop().await;
}
