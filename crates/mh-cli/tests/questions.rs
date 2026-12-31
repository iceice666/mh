//! The agent asks the user something with `ask_user`.

mod common;

use std::sync::Arc;

use common::{App, FakeLlm, Step, app, call, check_log, find, soon, text};
use contract_agent::{
    AgentError, EventStream, Message, Question, QuestionId, Reply, SessionEvent, SessionId,
    SessionItem, SessionState, TurnOutcome,
};
use serde_json::json;

/// The next question of the agent.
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

async fn state(a: &App, session: &SessionId) -> SessionState {
    let page = a.agent.list_sessions(None, 10).await.unwrap();
    let found = page.sessions.into_iter().find(|info| info.id == *session);
    found.unwrap().state
}

/// What the model got as the result of its last call.
fn result(llm: &FakeLlm) -> String {
    let request = llm.last_request();
    let mut results = request.messages.iter().filter_map(|message| match message {
        Message::ToolResult { content, .. } => Some(content.clone()),
        _ => None,
    });
    results.next_back().expect("a result")
}

fn question(multiple: bool) -> serde_json::Value {
    json!({
        "question": "Which database?",
        "options": [
            {"label": "SQLite", "description": "One file."},
            {"label": "Postgres"},
        ],
        "multiple": multiple,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn the_reply_of_the_user_goes_to_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![call("1", "ask_user", question(false))]),
        Step::Reply(vec![call("2", "ask_user", question(true))]),
        Step::Reply(vec![call(
            "3",
            "ask_user",
            json!({"question": "And the name?"}),
        )]),
        Step::Reply(vec![call("4", "ask_user", json!({"question": "Sure?"}))]),
        Step::Reply(vec![call("5", "ask_user", json!({"question": " "}))]),
        Step::Reply(vec![text("Done.")]),
    ]);
    let a = app(dir.path(), llm.clone(), vec![Arc::new(tool_ask::ToolAsk)]).await;
    let session = a.session("s").await;
    let mut events = a.agent.subscribe(session.clone(), None).await.unwrap();
    let turn = a.prompt(&session, "Set it up").await;
    let answer = |question: &QuestionId, reply: Reply| {
        a.agent.answer(session.clone(), question.clone(), reply)
    };

    // One option. The question waits, and the list says that the session needs the user.
    let (first, ask) = asked(&mut events).await;
    assert_eq!(
        (ask.text.as_str(), ask.options.len(), ask.multiple),
        ("Which database?", 2, false)
    );
    assert_eq!(ask.options[0].description.as_deref(), Some("One file."));
    assert_eq!(state(&a, &session).await, SessionState::WaitingAnswer);
    // A reply that does not fit changes nothing.
    for wrong in [vec![2], vec![0, 1], vec![], vec![1, 1]] {
        let refused = answer(&first, Reply::Options(wrong.clone())).await;
        assert!(
            matches!(refused, Err(AgentError::InvalidAnswer(_))),
            "{wrong:?}: {refused:?}"
        );
    }
    answer(&first, Reply::Options(vec![1])).await.unwrap();
    // The same reply again is fine: the first answer can have been lost. Another one
    // is too late.
    answer(&first, Reply::Options(vec![1])).await.unwrap();
    let late = answer(&first, Reply::Skipped).await;
    assert_eq!(
        late,
        Err(AgentError::AlreadyAnswered(Reply::Options(vec![1])))
    );

    // Several options, own words, and no answer at all.
    let (second, _) = asked(&mut events).await;
    assert_eq!(result(&llm), "Postgres");
    answer(&second, Reply::Options(vec![1, 0])).await.unwrap();
    let (third, ask) = asked(&mut events).await;
    assert_eq!(result(&llm), "Postgres\nSQLite");
    assert!(ask.options.is_empty());
    answer(&third, Reply::Text("orders".to_string()))
        .await
        .unwrap();
    let (fourth, _) = asked(&mut events).await;
    assert_eq!(result(&llm), "orders");
    answer(&fourth, Reply::Skipped).await.unwrap();

    // A question without words is an error for the model, and nobody is asked.
    assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);
    assert_eq!(result(&llm), "the question is empty");
    assert_eq!(state(&a, &session).await, SessionState::Idle);
    let unknown = answer(&QuestionId::new("nothing"), Reply::Skipped).await;
    assert!(matches!(unknown, Err(AgentError::NotFound(_))));
    let log = a.log(&session).await;
    check_log(&log);
    let replies = log
        .iter()
        .filter(|e| matches!(e, SessionEvent::QuestionAnswered { .. }));
    assert_eq!(replies.count(), 4);
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_turn_that_ends_while_a_question_waits() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![call("1", "ask_user", question(false))]),
        Step::Reply(vec![text("Later.")]),
    ]);
    let a = app(dir.path(), llm.clone(), vec![Arc::new(tool_ask::ToolAsk)]).await;
    let session = a.session("s").await;
    let mut events = a.agent.subscribe(session.clone(), None).await.unwrap();
    let turn = a.prompt(&session, "Set it up").await;
    let (question, _) = asked(&mut events).await;
    a.agent.cancel(turn.clone()).await.unwrap();
    assert!(matches!(
        a.ended(&session, &turn).await,
        TurnOutcome::Cancelled { .. }
    ));

    // The log is whole: the question has a reply, which says that nobody gave one.
    let log = a.log(&session).await;
    check_log(&log);
    let reply = log.iter().find_map(|event| match event {
        SessionEvent::QuestionAnswered { reply, .. } => Some(reply.clone()),
        _ => None,
    });
    assert_eq!(reply, Some(Reply::Skipped));
    assert_eq!(state(&a, &session).await, SessionState::Idle);
    // An answer that comes now is too late, and it is not the same as no answer.
    let late = a
        .agent
        .answer(session.clone(), question.clone(), Reply::Options(vec![0]));
    assert_eq!(late.await, Err(AgentError::AlreadyAnswered(Reply::Skipped)));
    a.agent
        .answer(session.clone(), question, Reply::Skipped)
        .await
        .unwrap();

    // The session goes on, and the model sees that the call had no result.
    let turn = a.prompt(&session, "Again").await;
    soon(a.ended(&session, &turn)).await;
    check_log(&a.log(&session).await);
    a.stop().await;
}
