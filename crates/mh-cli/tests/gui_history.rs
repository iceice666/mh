//! What the user does with the history of a conversation in the window.

mod common;
#[path = "common/window.rs"]
mod window;

use common::{FakeLlm, Step, call, text};
use contract_llm::Message;
use mh_cli::launch;
use serde_json::json;
use ui_native_api::testing::Screen;
use window::Test;

fn count(screen: &mut Screen, exactly: &str) -> usize {
    let all = screen.text();
    all.iter().filter(|said| *said == exactly).count()
}

#[test]
fn switching_sessions_and_starting_over_keeps_each_draft() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![text("First reply.")]),
        Step::Reply(vec![text("Second reply.")]),
    ]);
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    for (title, answer, draft) in [
        ("Alpha", "Answer: First reply.", "draft A"),
        ("Beta", "Answer: Second reply.", "draft B"),
    ] {
        test.screen.click("Message");
        test.screen.write(title);
        test.screen.press("enter");
        test.screen.shows(answer);
        test.screen.click("Message");
        test.screen.write(draft);
        test.screen.click("New session");
        test.screen.shows("What should the agent work on?");
    }
    test.screen.click("Message");
    test.screen.write("draft C");
    // Don't wait for the first history to arrive before picking the next one.
    for title in ["Alpha", "Beta", "Alpha", "Beta", "New session"] {
        test.screen.click(title);
    }
    test.screen.shows("What should the agent work on?");
    test.screen.shows("draft C");
    assert!(!test.screen.has("Answer:"));
    test.screen.click("Beta");
    test.screen.shows("Answer: Second reply.");
    test.screen.shows("draft B");
    assert!(!test.screen.has("Answer: First reply."));
    test.screen.click("Alpha");
    test.screen.shows("Answer: First reply.");
    test.screen.shows("draft A");
    assert!(!test.screen.has("Answer: Second reply."));
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn a_copy_of_a_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![text("First.")]),
        Step::Reply(vec![text("Second.")]),
        Step::Reply(vec![text("Another second.")]),
    ]);
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1300.0, 1000.0);
    for (said, answer) in [("one", "Answer: First."), ("two", "Answer: Second.")] {
        test.screen.click("Message");
        test.screen.write(said);
        test.screen.press("enter");
        test.screen.shows(answer);
    }
    assert_eq!(count(&mut test.screen, "one"), 1);

    // The first of the two ends is the place for the copy. The window shows the copy:
    // the first turn is there, the second one is not.
    test.screen.click("Fork the conversation after: First.");
    test.screen
        .until("the copy", |screen| !screen.has("Answer: Second."));
    test.screen.shows("Answer: First.");
    // The list has both, and they have the same title.
    test.screen
        .until("two sessions", |screen| count(screen, "one") == 2);

    // The copy goes on in its own way.
    test.screen.click("Message");
    test.screen.write("two, in another way");
    test.screen.press("enter");
    test.screen.shows("Answer: Another second.");
    let request = llm.last_request();
    let said = request.messages.iter().filter_map(|message| match message {
        Message::User { text, .. } => Some(text.as_str()),
        _ => None,
    });
    assert_eq!(said.collect::<Vec<_>>(), ["one", "two, in another way"]);
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn the_files_go_back_and_forth() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path();
    std::fs::write(work.join("a.txt"), "old\n").unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    let change = json!({"command": "echo new > a.txt; echo x > made.txt"});
    llm.push([
        Step::Reply(vec![call("1", "shell", change)]),
        Step::Reply(vec![text("Done.")]),
    ]);
    let (runtime, plugins) = test.plugins(work, "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1300.0, 1000.0);
    test.screen.write("Change it");
    test.screen.press("enter");
    test.screen.click("Approve");
    test.screen.shows("Answer: Done.");
    let read = |name: &str| std::fs::read_to_string(work.join(name)).ok();
    assert_eq!(read("a.txt").as_deref(), Some("new\n"));

    // The user sees first which files would change, and nothing has changed yet. The
    // button moves when the window has heard what the turn did.
    test.screen.shows("Review changes, 2 files changed");
    test.screen.click("Put the files back to before: Done.");
    test.screen
        .shows("These files go back to how they were before this turn: a.txt, made.txt.");
    assert_eq!(read("a.txt").as_deref(), Some("new\n"));
    test.screen.click("Put 2 files back");
    test.screen
        .shows("The files are as they were before this turn.");
    assert_eq!(
        (read("a.txt").as_deref(), read("made.txt")),
        (Some("old\n"), None)
    );
    // The conversation is as it was.
    assert!(test.screen.has("Answer: Done."));

    // And back again.
    test.screen.click("Undo the restore of the files");
    test.screen.until("no word about a restore", |screen| {
        !screen.has("as they were before this turn")
    });
    assert_eq!(read("a.txt").as_deref(), Some("new\n"));
    assert_eq!(read("made.txt").as_deref(), Some("x\n"));
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn a_sentence_of_long_ago() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    let filler = |n: usize| format!("Filler {n}.\n\n{}", "One more paragraph.\n\n".repeat(8));
    llm.push([Step::Reply(vec![text("The heron stands in the reeds.")])]);
    llm.push((1..=12).map(|n| Step::Reply(vec![text(&filler(n))])));
    // The conversation is from before the window, and much longer than the window is
    // high.
    let (data, model) = (dir.path().to_path_buf(), llm.clone());
    test.wait(async move {
        let a = common::app(&data, model, vec![]).await;
        let session = a.session("old").await;
        let turn = a.prompt(&session, "Where is the heron?").await;
        a.ended(&session, &turn).await;
        for n in 1..=12 {
            let turn = a.prompt(&session, &format!("Go on {n}")).await;
            a.ended(&session, &turn).await;
        }
        a.stop().await;
    });
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1300.0, 1000.0);

    // The words are in no title, so the list of the sessions has nothing. The message
    // is found.
    test.screen.click("Search the sessions");
    test.screen.write("reeds");
    test.screen.shows("In the conversations");
    assert!(!test.screen.has("Answer: The heron"));
    let title = "Where is the heron?";
    test.screen.click(&format!(
        "The model in {title}: The heron stands in the reeds."
    ));
    // The window shows the session at that message, not at its end.
    test.screen.shows("Answer: The heron stands in the reeds.");
    assert!(!test.screen.has("Answer: Filler 12."));

    // Another message of the session that is on the screen, far from this one.
    test.screen.click("Search the sessions");
    test.screen.press("secondary-a");
    test.screen.write("go on 12");
    test.screen.click(&format!("You in {title}: Go on 12"));
    test.screen.shows("You: Go on 12");
    test.screen
        .until("the first message out of view", |screen| {
            !screen.has("Answer: The heron")
        });
    // And back to the first one, by what the user wrote.
    test.screen.click("Search the sessions");
    test.screen.press("secondary-a");
    test.screen.write("is the heron");
    test.screen.click(&format!("You in {title}: {title}"));
    test.screen.shows("You: Where is the heron?");
    assert!(!test.screen.has("You: Go on 12"));

    // Without words there is nothing from the conversations.
    test.screen.click("Search the sessions");
    test.screen.press("secondary-a");
    test.screen.press("backspace");
    test.screen
        .until("no hits", |screen| !screen.has("In the conversations"));
    test.wait(async move { runtime.shutdown().await });
}
