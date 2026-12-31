//! The files with the instructions of the user go to the model.

mod common;

use std::sync::Arc;

use agent_instructions::AgentInstructions;
use common::{FakeLlm, Step, app, text};
use contract_agent::SessionEvent;
use contract_llm::Message;

#[tokio::test(flavor = "multi_thread")]
async fn the_instructions_are_the_start_of_each_request() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // The working directory `work` is in a repository, one level below its top.
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::create_dir_all(root.join("work")).unwrap();
    std::fs::create_dir_all(root.join("config")).unwrap();
    std::fs::write(root.join("config/AGENTS.md"), "Answer in short sentences.").unwrap();
    std::fs::write(root.join("AGENTS.md"), "The tests run with `make test`.").unwrap();
    std::fs::write(root.join("work/AGENTS.md"), "This directory is generated.").unwrap();
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![text("First.")]),
        Step::Reply(vec![text("Second.")]),
        Step::Reply(vec![text("Third.")]),
    ]);
    let instructions = AgentInstructions::new(root.join("config"));
    let a = app(root, llm.clone(), vec![Arc::new(instructions)]).await;
    let session = a.session("s").await;

    let turn = a.prompt(&session, "one").await;
    a.ended(&session, &turn).await;
    let first = llm.last_request().messages;
    let Message::User { text: told, .. } = &first[0] else {
        panic!("{first:?}");
    };
    let parts = ["short sentences", "make test", "is generated"];
    let places: Vec<_> = parts.map(|part| told.find(part)).to_vec();
    assert!(
        places.iter().all(Option::is_some) && places.is_sorted(),
        "{told}"
    );
    assert_eq!(first[1], Message::user("one"));

    // The next request begins with the same messages, so a provider can use what it
    // kept of them.
    let turn = a.prompt(&session, "two").await;
    a.ended(&session, &turn).await;
    let second = llm.last_request().messages;
    assert_eq!(second[..first.len()], first[..]);
    assert_eq!(second.len(), first.len() + 2);

    // A file that changed is read again.
    std::fs::write(
        root.join("work/AGENTS.md"),
        "This directory is written by hand.",
    )
    .unwrap();
    let turn = a.prompt(&session, "three").await;
    a.ended(&session, &turn).await;
    let third = llm.last_request().messages;
    let Message::User { text: told, .. } = &third[0] else {
        panic!("{third:?}");
    };
    assert!(told.contains("written by hand") && !told.contains("is generated"));
    assert_eq!(third[1..second.len()], second[1..]);

    // The instructions are not a part of the conversation: the log has only what the
    // user said.
    let log = a.log(&session).await;
    let said = log
        .iter()
        .filter(|e| matches!(e, SessionEvent::UserMessage { .. }));
    assert_eq!(said.count(), 3);
    a.stop().await;
}
