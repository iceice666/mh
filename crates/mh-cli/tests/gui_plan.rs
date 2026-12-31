//! Plan mode and the plan of the agent in the window.

mod common;
#[path = "common/window.rs"]
mod window;

use common::{FakeLlm, Step, call, text};
use mh_cli::launch;
use serde_json::json;
use ui_native_api::testing::Screen;
use window::Test;

fn steps(states: [&str; 3]) -> Step {
    let texts = ["Read the code", "Change the limit", "Run the tests"];
    let step = |(text, status): (&&str, &str)| json!({"text": text, "status": status});
    let steps: Vec<_> = texts.iter().zip(states).map(step).collect();
    Step::Reply(vec![call("p", "update_plan", json!({"steps": steps}))])
}

#[test]
fn a_plan_in_the_window() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    let write = call("w", "write_file", json!({"path": "a.txt", "content": "x"}));
    llm.push([
        Step::Reply(vec![call(
            "1",
            "propose_plan",
            json!({"plan": "Raise the limit to 20."}),
        )]),
        steps(["in_progress", "pending", "pending"]),
        Step::Reply(vec![text("I read the code.")]),
        steps(["done", "done", "in_progress"]),
        Step::Reply(vec![write]),
        Step::Reply(vec![text("All done.")]),
    ]);
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1300.0, 1000.0);
    test.screen.click("Tasks");
    test.screen
        .shows("The plan of the agent shows here when the session has started.");

    // The user chooses plan mode for the new session.
    test.screen.click("Ask before changes");
    test.screen.click("Plan");
    test.screen.click("Message");
    test.screen.write("Raise the limit");
    test.screen.press("enter");
    // The plan of the model is a question, with what the user can do with it.
    test.screen
        .shows("Question: The agent proposes this plan:\n\nRaise the limit to 20.");
    test.screen
        .click("Start, and do not ask for changes of files");
    // The mode of the session changed, and the same turn goes on.
    test.screen.shows("Accept edits");
    test.screen.shows("In progress: Read the code");
    assert!(test.screen.has("To do: Change the limit") && test.screen.has("To do: Run the tests"));
    test.screen.shows("Answer: I read the code.");
    // The list follows the model in the next turn.
    test.screen.click("Message");
    test.screen.write("Go on");
    test.screen.press("enter");
    test.screen.shows("In progress: Run the tests");
    assert!(test.screen.has("Done: Read the code") && test.screen.has("Done: Change the limit"));
    assert!(!test.screen.has("To do:"));
    // The change of the file ran without a question.
    test.screen.shows("Answer: All done.");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "x"
    );
    assert!(!test.screen.has("Approve"));
    test.screen.shows("No task was given to another agent.");

    // A new session has no plan.
    test.screen.click("New session");
    test.screen
        .shows("The plan of the agent shows here when the session has started.");
    test.wait(async move { runtime.shutdown().await });
}

/// The user makes the model go on from a summary. The window keeps the whole
/// conversation.
#[test]
fn a_summary_for_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![text("The limit is 10.")]),
        Step::Reply(vec![text("The user asked for the limit, which is 10.")]),
        Step::Reply(vec![text("You are welcome.")]),
    ]);
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1300.0, 1000.0);
    test.screen.write("What is the limit?");
    test.screen.press("enter");
    test.screen.shows("Answer: The limit is 10.");

    test.screen.press("secondary-shift-p");
    test.screen
        .until("commands", |screen| screen.has("Run a command"));
    test.screen.write("summarise the conversation");
    test.screen.press("enter");
    test.screen
        .shows("The model goes on from a summary of what is above");
    // Nothing of the conversation is gone from the screen.
    assert!(test.screen.has("You: What is the limit?"));
    assert!(test.screen.has("Answer: The limit is 10."));

    test.screen.click("Message");
    test.screen.write("Thanks");
    test.screen.press("enter");
    test.screen.shows("Answer: You are welcome.");
    // The model got the summary and the new message, and not what came before.
    let request = llm.last_request();
    assert_eq!(request.messages.len(), 2);
    let first = format!("{:?}", request.messages[0]);
    assert!(
        first.contains("The user asked for the limit, which is 10."),
        "{first}"
    );
    assert!(!first.contains("What is the limit?"));
    test.wait(async move { runtime.shutdown().await });
}
