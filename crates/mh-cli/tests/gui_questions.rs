//! The questions of the agent in the window.

mod common;
#[path = "common/window.rs"]
mod window;

use common::{FakeLlm, Step, call, text};
use contract_llm::Message;
use mh_cli::launch;
use serde_json::json;
use ui_native_api::testing::Screen;
use window::Test;

/// What the model got as the result of its last call.
fn result(llm: &FakeLlm) -> String {
    let request = llm.last_request();
    let mut results = request.messages.iter().filter_map(|message| match message {
        Message::ToolResult { content, .. } => Some(content.clone()),
        _ => None,
    });
    results.next_back().expect("a result")
}

#[test]
fn the_user_answers_the_agent() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    let options = json!([
        {"label": "SQLite", "description": "One file."},
        {"label": "Postgres"},
    ]);
    let ask = |id: &str, question: &str, multiple: bool| {
        let args = json!({"question": question, "options": options, "multiple": multiple});
        Step::Reply(vec![call(id, "ask_user", args)])
    };
    llm.push([
        ask("1", "Which database?", false),
        ask("2", "Which ones for the tests?", true),
        Step::Reply(vec![call(
            "3",
            "ask_user",
            json!({"question": "And its name?"}),
        )]),
        Step::Reply(vec![call(
            "4",
            "ask_user",
            json!({"question": "Are you sure?"}),
        )]),
        Step::Reply(vec![text("All set.")]),
    ]);
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1200.0, 1000.0);
    test.screen.write("Set it up");
    test.screen.press("enter");

    // One option: a click is the answer. The status says that the session waits.
    test.screen.shows("Question: Which database?");
    test.screen.shows("Waiting for an answer");
    test.screen.click("Postgres");
    test.screen.shows("Question: Which database? You: Postgres");
    // Several options: the user chooses, and then sends the choice.
    test.screen.shows("Question: Which ones for the tests?");
    assert_eq!(result(&llm), "Postgres");
    test.screen.click("SQLite");
    test.screen.click("Postgres");
    test.screen.click("Send the choice");
    test.screen.shows("You: SQLite\nPostgres");
    // No options: the user writes.
    test.screen.shows("Question: And its name?");
    assert_eq!(result(&llm), "SQLite\nPostgres");
    test.screen.click("Your answer");
    test.screen.write("orders");
    test.screen.press("enter");
    test.screen.shows("Question: And its name? You: orders");
    // The user leaves it to the agent.
    test.screen.shows("Question: Are you sure?");
    assert_eq!(result(&llm), "orders");
    test.screen.click("Skip the question");
    test.screen.shows("Answer: All set.");
    assert!(result(&llm).contains("decide by yourself"));
    // The turn is over: its questions are part of its work and are folded.
    test.screen.shows("Worked for ");
    assert!(!test.screen.has("Question: Which database?"));
    assert!(
        !test
            .screen
            .has("Question, left to the agent: Are you sure?")
    );
    let summary = test
        .screen
        .text()
        .into_iter()
        .find(|text| text.starts_with("Worked for "))
        .expect("the summary of the turn");
    test.screen.click(&summary);
    test.screen
        .shows("Question, left to the agent: Are you sure?");
    test.screen.shows("Question: Which database? You: Postgres");
    // The keys are for the next message again.
    test.screen.write("thanks");
    test.screen.until("the text in the input", |screen| {
        screen.text().iter().any(|said| said == "thanks")
    });
    test.wait(async move { runtime.shutdown().await });
}
