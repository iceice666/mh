//! A summary takes the place of a long history, for the model only.

mod common;

use common::{FakeLlm, Step, app, call, check_log, text};
use contract_agent::{AgentError, Message, ModelInfo, SessionEvent, TurnOutcome};
use contract_llm::{LlmError, LlmErrorKind};
use serde_json::json;

/// The model of the tests reports 10 tokens of input for each call. With this window
/// each call fills the context, with `None` no call does.
fn models(context_window: Option<u64>) -> Vec<ModelInfo> {
    vec![ModelInfo {
        id: "fake/default".parse().unwrap(),
        context_window,
        efforts: Vec::new(),
        images: Some(Vec::new()),
    }]
}

fn texts(messages: &[Message]) -> Vec<String> {
    let text = |message: &Message| match message {
        Message::User { text, .. } => format!("user: {text}"),
        Message::Assistant { content, .. } => format!("assistant: {} blocks", content.len()),
        Message::ToolResult { content, .. } => format!("result: {content}"),
    };
    messages.iter().map(text).collect()
}

fn summaries(log: &[SessionEvent]) -> Vec<String> {
    let summary = |event: &SessionEvent| match event {
        SessionEvent::Compacted { summary, .. } => Some(summary.clone()),
        _ => None,
    };
    log.iter().filter_map(summary).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_context_becomes_a_summary() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("work")).unwrap();
    std::fs::write(dir.path().join("work/a.txt"), "the limit is 10").unwrap();
    let llm = FakeLlm::default();
    *llm.models.lock().unwrap() = models(Some(12));
    llm.push([
        Step::Reply(vec![call("1", "read_file", json!({"path": "a.txt"}))]),
        Step::Reply(vec![text(
            "The user asked for the limit. It is 10, in a.txt.",
        )]),
        Step::Reply(vec![text("It is 10.")]),
        Step::Reply(vec![text("The limit is 10. The user knows it.")]),
        Step::Reply(vec![text("You are welcome.")]),
    ]);
    let a = app(dir.path(), llm.clone(), vec![]).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "What is the limit?").await;
    assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);

    // The first call filled the context. Before the next one, a model wrote a summary
    // of all that was there: it got the whole history, no tools, and the question for
    // the summary at the end.
    let requests = llm.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 3);
    let asked = texts(&requests[1].messages);
    assert_eq!(
        asked[..3],
        [
            "user: What is the limit?",
            "assistant: 1 blocks",
            "result: the limit is 10"
        ]
    );
    assert!(asked[3].starts_with("user: Write the summary"), "{asked:?}");
    assert!(requests[1].tools.is_empty() && !requests[0].tools.is_empty());
    // The call after it starts from the summary, and has nothing of before.
    let after = texts(&requests[2].messages);
    assert_eq!(after.len(), 1);
    assert!(after[0].starts_with("user: This is a summary of the conversation up to here."));
    assert!(after[0].ends_with("\n\nThe user asked for the limit. It is 10, in a.txt."));

    // The next turn: the context is full again, and the new summary is made from the
    // old one and what came after it.
    let turn = a.prompt(&session, "Thanks").await;
    assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);
    let requests = llm.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 5);
    let asked = texts(&requests[3].messages);
    assert_eq!(asked.len(), 3);
    assert!(asked[0].ends_with("It is 10, in a.txt.") && asked[1] == "assistant: 1 blocks");
    let after = texts(&requests[4].messages);
    assert_eq!(after.len(), 2);
    assert!(after[0].ends_with("\n\nThe limit is 10. The user knows it."));
    assert_eq!(after[1], "user: Thanks");

    // The user still has everything: the log lost nothing, and has the summaries.
    let log = a.log(&session).await;
    check_log(&log);
    assert_eq!(summaries(&log).len(), 2);
    let said = log
        .iter()
        .filter(|e| matches!(e, SessionEvent::UserMessage { .. }));
    assert_eq!(said.count(), 2);
    let results = log
        .iter()
        .filter(|e| matches!(e, SessionEvent::ToolResult { .. }));
    assert_eq!(results.count(), 1);
    let covers = log.iter().find_map(|event| match event {
        SessionEvent::Compacted { covers, .. } => Some(*covers),
        _ => None,
    });
    // The first summary ends at the result of the call, which is the fifth event.
    assert_eq!(covers, Some(5));
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_user_asks_for_a_summary() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    *llm.models.lock().unwrap() = models(None);
    let no_model = LlmError::new(LlmErrorKind::Refused, "no summary today");
    llm.push([
        Step::Reply(vec![text("Hello.")]),
        Step::Fail(no_model),
        Step::Reply(vec![text("They said hello.")]),
        Step::Reply(vec![text("Hello again.")]),
        Step::Hang("Thinking"),
    ]);
    let a = app(dir.path(), llm.clone(), vec![]).await;
    let session = a.session("s").await;
    // Nothing to cover yet: no model is asked.
    a.agent.compact(session.clone()).await.unwrap();
    assert!(llm.requests.lock().unwrap().is_empty());
    let turn = a.prompt(&session, "Hi").await;
    a.ended(&session, &turn).await;

    // A model that fails leaves the history as it is.
    let failed = a.agent.compact(session.clone()).await;
    assert!(matches!(failed, Err(AgentError::Internal(why)) if why.contains("no summary today")));
    assert!(summaries(&a.log(&session).await).is_empty());
    a.agent.compact(session.clone()).await.unwrap();
    assert_eq!(summaries(&a.log(&session).await), ["They said hello."]);
    // Nothing came after it, so a second time is nothing to do.
    let before = llm.requests.lock().unwrap().len();
    a.agent.compact(session.clone()).await.unwrap();
    assert_eq!(llm.requests.lock().unwrap().len(), before);

    // The next turn starts from the summary.
    let turn = a.prompt(&session, "Hi again").await;
    a.ended(&session, &turn).await;
    let sent = texts(&llm.last_request().messages);
    assert_eq!(sent.len(), 2);
    assert!(sent[0].ends_with("\n\nThey said hello.") && sent[1] == "user: Hi again");

    // Not while a turn runs: then the agent does it by itself when it has to.
    let turn = a.prompt(&session, "Go on").await;
    a.streaming(&session).await;
    assert_eq!(
        a.agent.compact(session.clone()).await,
        Err(AgentError::SessionBusy)
    );
    a.agent.cancel(turn.clone()).await.unwrap();
    a.ended(&session, &turn).await;
    check_log(&a.log(&session).await);
    a.stop().await;
}
