//! A model gives a title to a new session.

mod common;

use std::time::Duration;

use common::{App, FakeLlm, Step, app, app_with, soon, text};
use contract_agent::{RenamedBy, SessionEvent, SessionId};
use contract_llm::{LlmError, LlmErrorKind, Message};

async fn title(a: &App, session: &SessionId) -> String {
    let page = a.agent.list_sessions(None, 10).await.unwrap();
    let found = page.sessions.into_iter().find(|info| info.id == *session);
    found.unwrap().title
}

async fn until_requests(llm: &FakeLlm, count: usize) {
    soon(async {
        while llm.requests.lock().unwrap().len() < count {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_turn_ends_with_a_title() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![text("The limit is 10, in src/lib.rs.")]),
        Step::Reply(vec![text(
            "\"Find the Limit of the Buffer.\"\n\nThat is my title.",
        )]),
        Step::Reply(vec![text("You are welcome.")]),
    ]);
    let a = app_with(dir.path(), llm.clone(), vec![], Some("fake/small")).await;
    let session = a.session("s").await;
    let turn = a
        .prompt(&session, "Where is the limit of the buffer?")
        .await;
    a.ended(&session, &turn).await;
    assert_eq!(
        title(&a, &session).await,
        "Where is the limit of the buffer?"
    );

    // The small model read the first message and the reply, and wrote one line.
    soon(async {
        while title(&a, &session).await != "Find the Limit of the Buffer" {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    let request = llm.last_request();
    assert_eq!(request.model.to_string(), "fake/small");
    assert!(request.tools.is_empty());
    let Some(Message::User { text: asked, .. }) = request.messages.first() else {
        panic!("{:?}", request.messages);
    };
    assert!(asked.contains("Where is the limit of the buffer?"));
    assert!(asked.contains("The limit is 10, in src/lib.rs."));
    let log = a.log(&session).await;
    let renamed = log.iter().find_map(|event| match event {
        SessionEvent::SessionRenamed { title, by } => Some((title.clone(), *by)),
        _ => None,
    });
    let expected = Some("Find the Limit of the Buffer".to_string());
    assert_eq!(renamed, Some((expected, RenamedBy::Model)));

    // Only the first turn: the next one asks no model for a title.
    let turn = a.prompt(&session, "Thanks").await;
    a.ended(&session, &turn).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(llm.requests.lock().unwrap().len(), 3);
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_title_that_is_not_written() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![text("One.")]),
        Step::Reply(vec![text("Two.")]),
        Step::Fail(LlmError::new(LlmErrorKind::Refused, "no title today")),
        Step::Reply(vec![text("Three.")]),
    ]);
    let a = app_with(dir.path(), llm.clone(), vec![], Some("fake/small")).await;

    // The user gave a name before: no model is asked, and the name stays.
    let named = a.session("named").await;
    let rename = a
        .agent
        .rename_session(named.clone(), Some("My own name".to_string()));
    rename.await.unwrap();
    let turn = a.prompt(&named, "first").await;
    a.ended(&named, &turn).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(llm.requests.lock().unwrap().len(), 1);
    assert_eq!(title(&a, &named).await, "My own name");

    // The call for the title fails: the start of the message stays the title, and
    // nobody tries again.
    let failed = a.session("failed").await;
    let turn = a.prompt(&failed, "second").await;
    a.ended(&failed, &turn).await;
    until_requests(&llm, 3).await;
    let turn = a.prompt(&failed, "third").await;
    a.ended(&failed, &turn).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(llm.requests.lock().unwrap().len(), 4);
    assert_eq!(title(&a, &failed).await, "second");
    let log = a.log(&failed).await;
    assert!(
        !log.iter()
            .any(|e| matches!(e, SessionEvent::SessionRenamed { .. }))
    );
    a.stop().await;

    // Without a small model nothing of this happens.
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([Step::Reply(vec![text("One.")])]);
    let a = app(dir.path(), llm.clone(), vec![]).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "first").await;
    a.ended(&session, &turn).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(llm.requests.lock().unwrap().len(), 1);
    a.stop().await;
}
