//! The search in what the user and the model said.

mod common;

use common::{App, FakeLlm, Step, app, call, key, text};
use contract_agent::{
    AgentError, MAX_SEARCH_BYTES, SearchHit, SearchPage, SessionEvent, SessionId, Speaker,
};
use serde_json::json;

async fn search(a: &App, words: &str) -> Vec<SearchHit> {
    let page = a.agent.search(words.to_string(), None, 50).await.unwrap();
    assert_eq!(page.next, None);
    page.hits
}

/// The text of the message that a hit points to.
async fn message(a: &App, hit: &SearchHit) -> (Speaker, String) {
    let log = a.log(&hit.session).await;
    match &log[hit.seq as usize - 1] {
        SessionEvent::UserMessage { input, .. } => (Speaker::User, input.text.clone()),
        SessionEvent::AssistantMessage { content, .. } => {
            let texts = content.iter().filter_map(|block| match block {
                contract_llm::Block::Text { text, .. } => Some(text.as_str()),
                _ => None,
            });
            (Speaker::Model, texts.collect::<Vec<_>>().join("\n"))
        }
        other => panic!("the hit points to {other:?}"),
    }
}

fn sessions(hits: &[SearchHit]) -> Vec<&SessionId> {
    hits.iter().map(|hit| &hit.session).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sentence_of_an_old_session_is_found() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![
            text("I look at the lighthouse first."),
            call("1", "no_such_tool", json!({"path": "pelican.txt"})),
        ]),
        Step::Reply(vec![text("The keeper wrote: 燈塔的燈每十秒閃一次。")]),
        Step::Reply(vec![text("Nothing about birds here.")]),
        Step::Reply(vec![text("A pelican eats fish.")]),
        Step::Reply(vec![text("The copy goes on about the harbour.")]),
    ]);
    let a = app(dir.path(), llm.clone(), vec![]).await;
    let (old, new) = (a.session("old").await, a.session("new").await);
    for (session, said) in [
        (&old, "Tell me about the Lighthouse"),
        (&old, "And the birds?"),
        (&new, "What does a pelican eat?"),
    ] {
        let turn = a.prompt(session, said).await;
        a.ended(session, &turn).await;
    }

    // The newest first: the reply of the first turn, then what the user wrote. Upper
    // and lower case are the same.
    let hits = search(&a, "lighthouse").await;
    assert_eq!(sessions(&hits), [&old, &old]);
    assert_eq!(
        (hits[0].by, hits[1].by),
        (Speaker::Model, Speaker::User),
        "{hits:?}"
    );
    assert!(hits[0].at >= hits[1].at);
    assert_eq!(hits[1].snippet, "Tell me about the Lighthouse");
    for hit in &hits {
        let (by, said) = message(&a, hit).await;
        assert_eq!(by, hit.by);
        assert!(said.to_lowercase().contains("lighthouse"), "{said}");
    }
    // A sentence without spaces, by a word in the middle of it and by two characters.
    for words in ["每十秒閃一次", "燈塔", "keeper 十秒"] {
        let hits = search(&a, words).await;
        assert_eq!(hits.len(), 1, "{words}");
        let said = message(&a, &hits[0]).await.1;
        assert_eq!(said, "The keeper wrote: 燈塔的燈每十秒閃一次。");
        assert!(hits[0].snippet.contains("燈塔的燈"), "{hits:?}");
    }
    // What a tool was called with and what it answered is not a message.
    assert_eq!(sessions(&search(&a, "pelican").await), [&new, &new]);
    assert!(search(&a, "no_such_tool").await.is_empty());
    assert!(search(&a, "lighthouse pelican").await.is_empty());
    assert!(search(&a, "   ").await.is_empty());
    let long = "a".repeat(MAX_SEARCH_BYTES + 1);
    let refused = a.agent.search(long, None, 50).await;
    assert_eq!(refused, Err(AgentError::TooLarge));

    // Page by page, and never more than asked for.
    let first = a.agent.search("e".into(), None, 2).await.unwrap();
    assert_eq!(first.hits.len(), 2);
    let mut all = first.hits.clone();
    let mut next = first.next;
    while let Some(cursor) = next {
        let page: SearchPage = a.agent.search("e".into(), Some(cursor), 2).await.unwrap();
        assert!(!page.hits.is_empty() && page.hits.len() <= 2);
        all.extend(page.hits);
        next = page.next;
    }
    assert_eq!(all, search(&a, "e").await);
    assert!(all.len() >= 5, "{all:?}");

    // A copy of a session has the messages too, and what comes later is its own.
    let end = a.log(&old).await.len() as u64;
    let copy = a.agent.fork_session(old.clone(), end, key("copy"));
    let copy = copy.await.unwrap();
    let turn = a.prompt(&copy, "And the harbour?").await;
    a.ended(&copy, &turn).await;
    let hits = search(&a, "lighthouse").await;
    assert_eq!(sessions(&hits), [&copy, &copy, &old, &old]);
    assert_eq!(sessions(&search(&a, "harbour").await), [&copy, &copy]);

    // An archived session is searched like the others. A deleted one is gone.
    a.agent.set_archived(old.clone(), true).await.unwrap();
    assert_eq!(search(&a, "lighthouse").await.len(), 4);
    a.agent.delete_session(copy.clone()).await.unwrap();
    assert_eq!(sessions(&search(&a, "lighthouse").await), [&old, &old]);
    assert!(search(&a, "harbour").await.is_empty());
    a.stop().await;

    // The next start finds the same.
    let a = app(dir.path(), llm, vec![]).await;
    let hits = search(&a, "lighthouse").await;
    assert_eq!(sessions(&hits), [&old, &old]);
    assert_eq!(search(&a, "燈塔").await.len(), 1);
    a.stop().await;
}
