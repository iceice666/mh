//! A copy of a session up to the end of one of its turns.

mod common;

use common::{App, FakeLlm, PromptNow, Step, app, check_log, input, key, text};
use contract_agent::{
    AgentError, ForkPoint, Message, Prompted, Seq, SessionEvent, SessionId, SessionItem, WhenBusy,
};
use futures_util::StreamExt as _;
use tokio::sync::mpsc;

/// The log with the number of each event.
async fn numbered(a: &App, session: &SessionId) -> Vec<(Seq, SessionEvent)> {
    let mut events = a.agent.subscribe(session.clone(), None).await.unwrap();
    let mut log = Vec::new();
    loop {
        match common::soon(events.next())
            .await
            .expect("the stream goes on")
        {
            SessionItem::Durable { seq, event, .. } => log.push((seq, event)),
            SessionItem::Snapshot(_) => return log,
            other => panic!("unexpected {other:?}"),
        }
    }
}

fn ends(log: &[(Seq, SessionEvent)]) -> Vec<Seq> {
    let end = |(seq, event): &(Seq, SessionEvent)| {
        matches!(event, SessionEvent::TurnEnded { .. }).then_some(*seq)
    };
    log.iter().filter_map(end).collect()
}

/// What the model got with its last request, in a few words.
fn sent(llm: &FakeLlm) -> Vec<String> {
    let text = |message: &Message| match message {
        Message::User { text, .. } => text.lines().last().unwrap_or_default().to_string(),
        Message::Assistant { .. } => "(reply)".to_string(),
        Message::ToolResult { content, .. } => content.clone(),
    };
    llm.last_request().messages.iter().map(text).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copy_goes_its_own_way() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![text("First.")]),
        Step::Reply(vec![text("Second.")]),
        Step::Reply(vec![text("Another second.")]),
        Step::Reply(vec![text("Third.")]),
    ]);
    let a = app(dir.path(), llm.clone(), vec![]).await;
    let first = a.session("s").await;
    for said in ["one", "two"] {
        let turn = a.prompt(&first, said).await;
        a.ended(&first, &turn).await;
    }
    let log = numbered(&a, &first).await;
    let ends = ends(&log);
    assert_eq!(ends.len(), 2);

    // Only the end of a turn is a place for a copy.
    let fork = |at: Seq, name: &str| a.agent.fork_session(first.clone(), at, key(name));
    for wrong in [ends[0] - 1, 1, 0, ends[1] + 5] {
        let refused = fork(wrong, "wrong").await;
        assert!(
            matches!(refused, Err(AgentError::InvalidFork(_))),
            "{wrong}: {refused:?}"
        );
    }
    let copy = fork(ends[0], "copy").await.unwrap();
    // The same request again makes no second session. Another request with its key
    // is a mistake.
    assert_eq!(fork(ends[0], "copy").await, Ok(copy.clone()));
    assert_eq!(fork(ends[1], "copy").await, Err(AgentError::KeyConflict));
    let all = a.agent.list_sessions(None, 10).await.unwrap().sessions;
    assert_eq!(all.len(), 2);

    // The copy has the events up to there, with their content, and says where it is
    // from.
    let copied = numbered(&a, &copy).await;
    assert_eq!(copied.len(), ends[0] as usize);
    let numbers: Vec<Seq> = copied.iter().map(|(seq, _)| *seq).collect();
    assert_eq!(numbers, (1..=ends[0]).collect::<Vec<_>>());
    for ((_, here), (_, there)) in copied.iter().zip(&log).skip(1) {
        assert_eq!(here, there);
    }
    let from = match &copied[0].1 {
        SessionEvent::SessionCreated { forked_from, .. } => forked_from.clone(),
        other => panic!("{other:?}"),
    };
    let point = ForkPoint {
        session: first.clone(),
        seq: ends[0],
    };
    assert_eq!(from, Some(point));
    let info = all.iter().find(|info| info.id == copy).unwrap();
    assert_eq!(info.title, "one");

    // Each one goes on without the other.
    let turn = a.prompt(&copy, "two, but another way").await;
    a.ended(&copy, &turn).await;
    assert_eq!(sent(&llm), ["one", "(reply)", "two, but another way"]);
    let turn = a.prompt(&first, "three").await;
    a.ended(&first, &turn).await;
    assert_eq!(sent(&llm), ["one", "(reply)", "two", "(reply)", "three"]);
    for session in [&first, &copy] {
        check_log(&a.log(session).await);
    }
    assert_eq!(numbered(&a, &copy).await.len(), ends[0] as usize + 4);
    a.stop().await;
}

/// The numbers of the events are new in a copy. What waited in the queue is not in
/// it, and a summary still covers the same events.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_of_a_session_with_a_queue_and_a_summary() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let (slow, parts) = mpsc::unbounded_channel();
    llm.push([
        Step::Slow(parts),
        Step::Reply(vec![text("Second.")]),
        Step::Reply(vec![text("They talked about two things.")]),
        Step::Reply(vec![text("Third.")]),
        Step::Reply(vec![text("Fourth, in the copy.")]),
    ]);
    let a = app(dir.path(), llm.clone(), vec![]).await;
    let first = a.session("s").await;
    let turn = a.prompt(&first, "one").await;
    // Two inputs wait while the turn runs. One of them goes back to the user.
    let queue = |said: &'static str| {
        a.agent
            .prompt(first.clone(), input(said), key(said), WhenBusy::Queue)
    };
    queue("two").await.unwrap();
    let Prompted::Queued(other) = queue("not this one").await.unwrap() else {
        panic!("the turn runs");
    };
    a.agent.unqueue(first.clone(), other).await.unwrap();
    slow.send("First.".to_string()).unwrap();
    drop(slow);
    a.ended(&first, &turn).await;
    // The input from the queue started the next turn by itself.
    common::soon(async {
        while ends(&numbered(&a, &first).await).len() < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    a.agent.compact(first.clone()).await.unwrap();
    let turn = a
        .agent
        .prompt_now(first.clone(), input("three"), key("three"));
    a.ended(&first, &turn.await.unwrap()).await;
    assert_eq!(sent(&llm), ["They talked about two things.", "three"]);

    let log = numbered(&a, &first).await;
    let copy = a
        .agent
        .fork_session(first.clone(), log.last().unwrap().0, key("copy"));
    let copy = copy.await.unwrap();
    let copied = numbered(&a, &copy).await;
    // Three events less: the two that waited, and the one that went back.
    assert_eq!(copied.len(), log.len() - 3);
    let is_of_queue = |(_, event): &(Seq, SessionEvent)| match event {
        SessionEvent::InputQueued { .. } | SessionEvent::InputUnqueued { .. } => true,
        SessionEvent::UserMessage { queued, .. } => queued.is_some(),
        _ => false,
    };
    assert!(!copied.iter().any(is_of_queue));
    check_log(&a.log(&copy).await);
    // The model of the copy gets the summary and what came after it, like the first
    // session would.
    let turn = a.prompt(&copy, "four").await;
    a.ended(&copy, &turn).await;
    let expected = ["They talked about two things.", "three", "(reply)", "four"];
    assert_eq!(sent(&llm), expected);
    a.stop().await;
}
