//! A task for another agent in the window: the user sees it and answers its request.

mod common;
#[path = "common/window.rs"]
mod window;

use common::{FakeLlm, Step, call, text};
use mh_cli::launch;
use serde_json::json;
use ui_native_api::testing::Screen;
use window::Test;

/// The label of the row of a session, which can end with its state.
fn row(screen: &mut Screen, title: &str) -> String {
    let start = format!("{title}, ");
    let mut found = None;
    screen.until(title, |screen| {
        let mut all = screen.text().into_iter();
        found = all.find(|said| said == title || said.starts_with(&start));
        found.is_some()
    });
    found.expect("it was there")
}

#[test]
fn a_task_that_needs_the_user() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    let task = json!({"agent": "default", "task": "Run the command"});
    llm.push([
        Step::Reply(vec![call("1", "task", task)]),
        Step::Reply(vec![call(
            "c",
            "shell",
            json!({"command": "echo ran > out.txt"}),
        )]),
        Step::Reply(vec![text("It ran.")]),
        Step::Reply(vec![text("All done.")]),
    ]);
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1300.0, 1000.0);
    test.screen.click("Tasks");
    test.screen.click("Message");
    test.screen.write("Go");
    test.screen.press("enter");

    // The task has a row below the session, and both say that something waits.
    let child = row(&mut test.screen, "Run the command");
    assert!(child.ends_with("waits for you"), "{child}");
    let parent = row(&mut test.screen, "Go");
    assert!(parent.ends_with("waits for you"), "{parent}");
    test.screen
        .shows("Task for default: Run the command, waits for you");
    // The request is in the session of the task. The user answers it there.
    test.screen.click(&child);
    test.screen.shows("You: Run the command");
    test.screen.shows("echo ran > out.txt");
    test.screen.click("Approve");
    test.screen.shows("Answer: It ran.");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("out.txt")).unwrap(),
        "ran\n"
    );

    // The session above got the answer of the task, and went on. Its row says other
    // things while it works, so the click waits for its end.
    let requests = llm.requests.clone();
    test.screen.until("the end of the turn", |_| {
        requests.lock().unwrap().len() == 4
    });
    let mut parent = String::new();
    test.screen.until("a row that is at rest", |screen| {
        parent = row(screen, "Go");
        !parent.ends_with("running") && !parent.ends_with("waits for you")
    });
    test.screen.click(&parent);
    test.screen.shows("Answer: All done.");
    test.screen.shows("Task for default: Run the command, done");
    test.wait(async move { runtime.shutdown().await });
}
