//! The window, in an app of gpui without a display.

mod common;
#[path = "../../siwc/tests/provider/mod.rs"]
mod provider;
#[path = "common/window.rs"]
mod window;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use auth_siwc::AuthSiwc;
use common::remote::{Proxy, TOKEN, free_addr, rpc_server};
use common::{FakeLlm, PromptNow, Step, app, call, key, plugin, text};
use contract_auth::{AuthService, ProviderId};
use contract_ui::{Action, Command, DataContribution, StatusItem, UiRegistry};
use mh_cli::{BUILT_IN_PROFILES, Host, Table, build, launch};
use mh_core::{Manifest, Plugin, PluginState, Runtime};
use mh_profile::{Paths, Profiles};
use provider::Provider;
use serde_json::json;
use tokio::sync::mpsc;
use ui_auth::UiAuth;
use ui_native_api::testing::Screen;
use window::{Plugins, Test, active, remote, says};

const UI: [&str; 9] = [
    "ui-auth",
    "ui-chat",
    "ui-files",
    "ui-review",
    "ui-sessions",
    "ui-shell",
    "ui-status",
    "ui-tasks",
    "ui-terminal",
];

#[test]
fn a_conversation_on_the_desktop() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![call("c", "shell", json!({"command": "echo it-ran"}))]),
        Step::Reply(vec![text("All **done**.")]),
        Step::Hang("thinking"),
    ]);
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.shows("New session");
    // Nothing happens without a text.
    test.screen.press("enter");
    test.screen.write("Say it");
    test.screen.press("enter");
    test.screen.shows("You: Say it");
    // The user sees the whole call before the decision.
    test.screen.shows("echo it-ran");
    test.screen.click("Approve");
    test.screen.shows("Answer: All **done**.");
    test.screen.shows("Worked for ");
    let work = row(&mut test.screen, "Worked for ");
    assert!(work.contains("1 command"), "{work}");
    test.screen.click(&work);
    test.screen.shows("Tool shell, done");
    test.screen.shows("fake/default");
    test.screen.shows("Context 11");
    // The list has it, and the input is empty again.
    test.screen.click("Say it");
    assert_eq!(llm.requests.lock().unwrap().len(), 2);
    test.screen.write("More");
    test.screen.press("enter");
    test.screen.shows("Answer: thinking");
    test.screen.click("Stop");
    test.screen.shows("The turn was cancelled");
    test.wait(async move { runtime.shutdown().await });
    assert_eq!(test.screen.windows(), 0);
}

#[test]
fn quitting_saves_the_last_draft_without_waiting_for_task_timeouts() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let (runtime, plugins) = test.profile(dir.path(), "desktop", &FakeLlm::default());
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.click("New conversation");
    test.screen.click("Message");
    test.screen.write("not sent yet");
    test.screen.press("secondary-q");
    test.screen
        .until("quit", |_| test.closed.try_recv().is_ok());

    let elapsed = test.wait(async move {
        let start = std::time::Instant::now();
        mh_cli::stop(&runtime).await;
        start.elapsed()
    });
    assert_eq!(test.screen.windows(), 0);
    let path = dir.path().join("mh/state/native-window.json");
    let state: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(state["chat.drafts"][""], "not sent yet");
    assert!(
        elapsed < mh_core::Limits::default().task_grace,
        "quit took {elapsed:?}"
    );
}

#[test]
fn the_window_keeps_its_layout() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("mh/state/window.json");
    let left = |file: &Path| -> serde_json::Value {
        let state = std::fs::read(file).unwrap();
        let state: serde_json::Value = serde_json::from_slice(&state).unwrap();
        state["shell"]["left"].clone()
    };
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let plugins = only_the_conversation(plugins);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1200.0, 800.0);
    test.screen.shows("Hide the left sidebar");
    assert!(says(&mut test.screen, "Sessions"));
    // A slot without a view takes no room, and has no switch. The plugins for the
    // right side and for the bottom are not in this window.
    for nothing in ["right sidebar", "bottom panel"] {
        assert!(!test.screen.has(nothing), "{nothing}");
    }

    // The border of the side follows the mouse, between its limits.
    test.screen.drag((264.0, 400.0), (400.0, 400.0));
    test.screen.click("Hide the left sidebar");
    test.screen.shows("Show the left sidebar");
    assert!(!says(&mut test.screen, "Sessions"));
    // The conversation is still there.
    assert!(test.screen.has("Message"));
    test.screen.press("secondary-b");
    test.screen.shows("Hide the left sidebar");
    assert!(says(&mut test.screen, "Sessions"));
    test.screen.drag((400.0, 400.0), (2000.0, 400.0));
    test.screen.press("secondary-b");
    test.screen.shows("Show the left sidebar");

    // A window that is too narrow hides the side, but does not forget that it is open.
    test.screen.press("secondary-b");
    test.screen.resize(700.0, 800.0);
    test.screen
        .until("a hidden side", |screen| !says(screen, "Sessions"));
    assert!(test.screen.has("Hide the left sidebar"));
    test.screen.resize(1200.0, 800.0);
    test.screen
        .until("the side", |screen| says(screen, "Sessions"));
    test.screen.press("secondary-b");
    test.screen.shows("Show the left sidebar");
    test.wait(async move { runtime.shutdown().await });
    let kept = left(&state);
    assert_eq!(kept["open"], false);
    assert_eq!(kept["size"], 640.0, "{kept}");

    // The next window is like the last one.
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let plugins = only_the_conversation(plugins);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1200.0, 800.0);
    test.screen.shows("Show the left sidebar");
    assert!(!says(&mut test.screen, "Sessions"));
    test.screen.click("Show the left sidebar");
    test.screen
        .until("the side", |screen| says(screen, "Sessions"));
    test.screen.drag((640.0, 400.0), (300.0, 400.0));
    test.wait(async move { runtime.shutdown().await });
    let kept = left(&state);
    assert_eq!(kept["open"], true);
    let size = kept["size"].as_f64().unwrap();
    assert!((size - 300.0).abs() < 4.0, "{size}");
}

#[test]
fn the_settings_of_the_window() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("mh/config/window.toml");
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1200.0, 800.0);
    test.screen.shows("Hide the left sidebar");

    test.screen.press("secondary-,");
    test.screen.shows("Close the settings");
    assert!(
        !test.screen.has("Hide the left sidebar"),
        "the settings cover the window"
    );
    test.screen.click("Appearance");
    test.screen.click("Dark");
    test.screen.click("Larger");
    test.screen.shows("Text size 16");
    let written = std::fs::read_to_string(&file).unwrap();
    assert!(written.contains("theme = \"dark\""), "{written}");
    assert!(written.contains("font_size = 16.0"), "{written}");

    // The next keys with a modifier become the shortcut of a command.
    let toggle = "Show or hide the left sidebar";
    test.screen.click("Keyboard shortcuts");
    test.screen.shows(&format!("{toggle}: secondary-b"));
    test.screen
        .click(&format!("Change the shortcut of {toggle}"));
    test.screen.shows(&format!("{toggle}: press the keys"));
    test.screen.press("y");
    test.screen.press("secondary-shift-y");
    test.screen.shows(&format!("{toggle}: secondary-shift-y"));
    // Two commands with the same keys: the page says which one has them.
    let settings = "Open the settings";
    test.screen
        .click(&format!("Change the shortcut of {settings}"));
    test.screen.press("secondary-shift-y");
    test.screen.shows("These keys already belong to");
    test.screen
        .click(&format!("Reset the shortcut of {settings}"));
    test.screen
        .until("no conflict", |screen| !screen.has("already belong"));
    test.screen.shows(&format!("{settings}: secondary-,"));
    // The search leaves only the commands that fit.
    test.screen.click("Search the commands");
    test.screen.write("bottom");
    test.screen.until("fewer commands", |screen| {
        !screen.has(&format!("{toggle}:"))
    });
    assert!(test.screen.has("Show or hide the bottom panel:"));

    // A notification to try it out, while the window is in front. The click comes back.
    test.screen.click("Notifications");
    test.screen.click("Send a test");
    let (title, _, clicked) = test.notification();
    assert_eq!(title, "A test of mh");
    clicked.expect("something to click")();
    test.screen.shows("The click on the test came back to mh.");
    test.notifications.1.store(true, Ordering::SeqCst);
    test.screen.click("Send a test");
    test.screen
        .shows("The system shows no notifications of mh: nobody shows them");

    test.screen.click("Close the settings");
    test.screen.shows("Hide the left sidebar");
    test.screen.press("secondary-b");
    assert!(
        test.screen.has("Hide the left sidebar"),
        "the old keys do nothing"
    );
    test.screen.press("secondary-shift-y");
    test.screen.shows("Show the left sidebar");
    test.wait(async move { runtime.shutdown().await });

    // The next window has the same settings.
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1200.0, 800.0);
    test.screen.shows("Show the left sidebar");
    test.screen.press("secondary-shift-y");
    test.screen.shows("Hide the left sidebar");
    test.screen.click("Settings");
    test.screen.click("Appearance");
    test.screen.shows("Text size 16");
    test.screen.click("Default");
    test.screen
        .until("the size of before", |screen| !screen.has("Text size 16"));
    test.screen.press("escape");
    test.screen.shows("Hide the left sidebar");
    test.wait(async move { runtime.shutdown().await });

    // A file that cannot be read does not keep the window closed.
    std::fs::write(&file, "[appearance]\ncolour = 1\n").unwrap();
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.shows("are not used");
    test.screen.shows("line 2");
    test.screen.press("secondary-b");
    test.screen.shows("Show the left sidebar");
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn the_list_of_the_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    let (parts, slow) = mpsc::unbounded_channel();
    llm.push([
        Step::Reply(vec![text("Done.")]),
        Step::Slow(slow),
        Step::Reply(vec![call("c", "shell", json!({"command": "echo hi"}))]),
        Step::Fail(contract_llm::LlmError::new(
            contract_llm::LlmErrorKind::Refused,
            "no",
        )),
    ]);
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1200.0, 800.0);
    test.screen.set_in_front(true);
    test.screen.shows("No session yet.");
    test.screen.write("First task");
    test.screen.press("enter");
    test.screen.shows("Answer: Done.");
    // The sessions of a directory are under its name.
    let name = dir.path().file_name().unwrap().to_string_lossy();
    let name = name.to_string();
    test.screen
        .shows(&format!("Directory {name}, 1 sessions, open"));
    // A new session can start there, whatever the directory of the agent is.
    test.screen.click(&format!("New session in {name}"));
    test.screen.shows("What should the agent work on?");
    let there = std::fs::canonicalize(dir.path()).unwrap();
    test.screen.until("the directory", |screen| {
        says(screen, there.to_str().unwrap())
    });
    test.screen.click("First task");
    test.screen.shows("Answer: Done.");

    // A click on the title gives the session another name.
    test.screen.click("Rename First task");
    test.screen.press("secondary-a");
    test.screen.write("  Parser ");
    test.screen.press("enter");
    test.screen.shows("Rename Parser");
    assert!(
        says(&mut test.screen, "Parser"),
        "the list has the name too"
    );
    // The same from the row, and a name that is given up.
    test.screen.click("Actions for Parser");
    test.screen.click("Rename");
    test.screen.press("secondary-a");
    test.screen.write("Lexer");
    test.screen.press("enter");
    test.screen.shows("Rename Lexer");

    // An archived session leaves the list, and comes back from the settings.
    test.screen.click("Actions for Lexer");
    test.screen.click("Archive");
    test.screen.shows("1 archived session");
    test.screen.shows("No session fits.");
    test.screen.click("1 archived session");
    test.screen.shows("Archived session Lexer");
    test.screen.click("Restore Lexer");
    test.screen.shows("No session is archived.");
    test.screen.click("Close the settings");
    test.screen
        .until("the session", |screen| says(screen, "Lexer"));
    assert!(!test.screen.has("archived session"));

    // A second session runs while the user looks at the first one.
    test.screen.press("secondary-n");
    test.screen.shows("What should the agent work on?");
    test.screen.write("Second task");
    test.screen.press("enter");
    test.screen.shows("Second task, running");
    parts.send("Working".to_string()).unwrap();
    test.screen.shows("Answer: Working");
    test.screen.click("Lexer");
    test.screen.shows("Answer: Done.");
    test.screen.click("Show running");
    test.screen
        .until("only the running one", |screen| !says(screen, "Lexer"));
    test.screen.click("Show all");
    // Its turn ends: the list marks it, and the window says so.
    drop(parts);
    test.screen.shows("Second task, unread");
    test.screen.shows("Second task: The turn is done.");
    assert!(test.notifications.0.lock().unwrap().is_empty());
    test.screen.click("Second task, unread");
    test.screen
        .until("a read session", |screen| says(screen, "Second task"));

    // A call that waits for an answer, while the user is in another program.
    test.screen.write("Run something");
    test.screen.set_in_front(false);
    test.screen.press("enter");
    test.screen.shows("Second task, waits for you");
    let shown = test.notification();
    let (title, body, _) = shown;
    assert_eq!(
        (title.as_str(), body.as_str()),
        ("Second task", "A call waits for your answer.")
    );
    test.screen.set_in_front(true);
    test.screen.click("Show waiting");
    test.screen
        .until("only the waiting one", |screen| !says(screen, "Lexer"));
    test.screen.click("Show all");
    // The search looks at the titles. Its shortcut opens the list when it is closed.
    test.screen.click("Hide the left sidebar");
    test.screen.shows("Show the left sidebar");
    test.screen.press("secondary-k");
    test.screen
        .until("the list", |screen| says(screen, "Sessions"));
    test.screen.write("lex");
    test.screen
        .until("only what fits", |screen| !screen.has("Second task, waits"));
    assert!(says(&mut test.screen, "Lexer"));
    test.screen.press("secondary-a backspace");
    test.screen.shows("Second task, waits for you");

    // The user is somewhere else when the turn fails: the system tells it, and a click
    // on that brings the session back.
    test.screen.click("Lexer");
    test.screen.shows("Answer: Done.");
    test.screen.click("Second task, waits for you");
    // The user goes away first: the turn can fail at once.
    test.screen.set_in_front(false);
    test.screen.click("Approve");
    test.screen.shows("Second task, failed");
    let shown = test.notification();
    let (title, body, clicked) = shown;
    assert_eq!(
        (title.as_str(), body.as_str()),
        ("Second task", "The turn failed.")
    );
    test.screen.click("Lexer");
    test.screen.shows("Answer: Done.");
    clicked.expect("something to click")();
    test.screen.shows("The turn failed. Failed: no");

    // A deleted session is gone, after one more question.
    test.screen.click("Actions for Second task");
    test.screen.click("Delete");
    test.screen.click("Keep Second task");
    test.screen.click("Actions for Second task");
    test.screen.click("Delete");
    test.screen.click("Delete Second task for good");
    // An old notification can still name it.
    test.screen.until("no session", |screen| {
        !screen.has("Actions for Second task")
    });
    // The conversation of a session that is gone makes room for a new one.
    test.screen.shows("What should the agent work on?");
    assert!(!test.screen.has("The turn failed"));
    test.wait(async move { runtime.shutdown().await });

    // The next window knows what the user has seen.
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen
        .until("the session", |screen| says(screen, "Lexer"));
    assert!(!test.screen.has("unread"));
    test.wait(async move { runtime.shutdown().await });
}

/// The whole text of the first element that begins with `start`, as a screen reader
/// says it.
fn row(screen: &mut Screen, start: &str) -> String {
    let all = screen.text();
    let found = all.iter().find(|text| text.starts_with(start));
    found
        .cloned()
        .unwrap_or_else(|| panic!("no row {start} in:\n{}", all.join("\n")))
}

#[test]
fn the_rows_of_a_conversation() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "one\ntwo\n").unwrap();
    std::fs::write(dir.path().join("b.txt"), "b\n").unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    let read = |id: &str, path: &str| call(id, "read_file", json!({"path": path}));
    let reasoning = contract_llm::Block::Reasoning {
        data: json!(1),
        summary: "Let me look at both files.".into(),
    };
    let edit = json!({"path": "a.txt", "old": "two\n", "new": "2\n3\n"});
    llm.push([
        Step::Think(
            "Let me look at both files.",
            vec![
                reasoning,
                read("1", "a.txt"),
                read("2", "b.txt"),
                call("3", "list_dir", json!({})),
            ],
        ),
        Step::Reply(vec![call("4", "edit_file", edit)]),
        Step::Reply(vec![call("5", "shell", json!({"command": "echo it-ran"}))]),
        Step::Reply(vec![text("All done.")]),
        Step::Priced(vec![text("Nothing.")], 0.25),
        Step::RetryAndHang("lost", "the real one"),
    ]);
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1200.0, 800.0);
    test.screen.set_in_front(true);
    test.screen.shows("No session yet.");
    test.screen.write("Change the file");
    test.screen.press("enter");

    // The thoughts of the model, and the calls that only look, on one row.
    test.screen.shows(
        "Thought for 0s \u{b7} read 2 files \u{b7} listed 1 directory Let me look at both files.",
    );
    // A change of a file asks with the change itself. Enter allows it once.
    test.screen.shows("Tool edit_file, waits for you");
    let asked = row(&mut test.screen, "Tool edit_file, waits for you");
    assert!(asked.contains("\"old\": \"two\\n\""), "{asked}");
    test.screen.press("enter");
    test.screen.shows("Tool edit_file, done Edited a.txt +2 -1");
    let written = std::fs::read_to_string(dir.path().join("a.txt")).unwrap();
    assert_eq!(written, "one\n2\n3\n");
    // A command says what it is, and Escape rejects it.
    test.screen.shows("Tool shell, waits for you");
    test.screen.press("escape");
    test.screen.shows("Answer: All done.");
    // The edit shortcut opens Review without expanding the tool log.
    test.screen.click("Files");
    test.screen
        .click("Review edits in workspace, 1 file edited");
    test.screen.shows("Last turn");
    // The same shortcut works after the automatic layout hid the right panel.
    for width in [920., 760.] {
        test.screen.resize(width, 800.);
        test.screen.shows("Show Review");
        test.screen
            .click("Review edits in workspace, 1 file edited");
        test.screen.shows("Last turn");
        test.screen.click("Hide the right sidebar");
        test.screen.shows("Search the sessions");
        test.screen.shows("Message");
    }
    test.screen.resize(1200., 800.);
    test.screen.shows("Last turn");
    let work = row(&mut test.screen, "Worked for ");
    assert!(work.contains("1 failed"), "{work}");
    test.screen.click(&work);
    test.screen.shows("Tool shell, failed echo it-ran");
    test.screen.click(&work);
    // The end of the turn: the time and the tokens of its four model calls.
    test.screen.shows("s \u{b7} 40 in \u{b7} 4 out");
    assert!(test.screen.has("Copy the reply"));
    assert!(test.screen.has("Context in the input 11"));

    // A model with a price says what the turn cost.
    test.screen.click("Message");
    test.screen.write("What did it cost");
    test.screen.press("enter");
    test.screen
        .shows("s \u{b7} 10 in \u{b7} 1 out \u{b7} $0.250");

    // A model call that starts again says why, and its first text is gone.
    test.screen.write("Once more");
    test.screen.press("enter");
    test.screen.shows("Answer: the real one");
    test.screen
        .shows("The model call failed: busy. Trying again in 0s");
    assert!(!test.screen.has("lost"));
    test.screen.click("Stop");
    test.screen
        .shows("The turn was cancelled. Cancelled: cancelled by the user");
    assert!(
        !test.screen.has("Trying again"),
        "the row is gone with the turn"
    );
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn the_work_of_a_turn_folds() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
    std::fs::write(dir.path().join("b.txt"), "two\n").unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    let read = |id: &str, path: &str| call(id, "read_file", json!({"path": path}));
    let reasoning = contract_llm::Block::Reasoning {
        data: json!(1),
        summary: "Let me look.".into(),
    };
    llm.push([
        Step::Think(
            "Let me look.",
            vec![reasoning, read("1", "a.txt"), read("2", "b.txt")],
        ),
        Step::Reply(vec![text("I look."), read("3", "b.txt")]),
        Step::Reply(vec![text("All done.")]),
    ]);
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1200.0, 800.0);
    test.screen.write("Change the file");
    test.screen.press("enter");
    test.screen.shows("Answer: All done.");
    // The turn is over: its work is folded, and only the answer and the turn's end
    // stay out.
    let summary = row(&mut test.screen, "Worked for ");
    assert!(summary.contains("3 reads"), "{summary}");
    test.screen.shows(&summary);
    assert!(!test.screen.has("Let me look."));
    assert!(!test.screen.has("Answer: I look."));
    assert!(!test.screen.has("Read b.txt"));
    test.screen.shows("You: Change the file");
    test.screen.shows("Answer: All done.");

    // Clicking the summary opens the whole work in its order.
    test.screen.click(&summary);
    test.screen.shows("Let me look.");
    test.screen.shows("Answer: I look.");
    test.screen.shows("Read b.txt");
    test.screen.shows("Answer: All done.");

    // And clicking it again folds it back.
    test.screen.click(&summary);
    test.screen
        .until("the folded work", |screen| !screen.has("Answer: I look."));
    assert!(!test.screen.has("Let me look."));
    assert!(test.screen.has("Answer: All done."));

    // A message from inside the folded work opens the work when the user finds it.
    test.screen.click("Search the sessions");
    test.screen.write("I look");
    test.screen.shows("In the conversations");
    test.screen.click("The model in Change the file: I look.");
    test.screen.shows("Answer: I look.");
    test.screen.shows("Let me look.");
    test.wait(async move { runtime.shutdown().await });

    // A new window opens the session with the finished turn folded again.
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.shows("Change the file");
    test.screen.click("Change the file");
    test.screen.shows("Answer: All done.");
    test.screen.shows("Worked for ");
    assert!(!test.screen.has("Answer: I look."));
    assert!(!test.screen.has("Let me look."));
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn messages_while_a_turn_runs() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    llm.models.lock().unwrap().push(contract_agent::ModelInfo {
        id: "fake/default".parse().unwrap(),
        context_window: None,
        efforts: vec![contract_agent::Effort("low".into())],
        images: None,
    });
    let (parts, slow) = mpsc::unbounded_channel();
    llm.push([
        Step::Slow(slow),
        Step::Reply(vec![text("Second.")]),
        Step::Hang("Third"),
    ]);
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1200.0, 800.0);
    test.screen.set_in_front(true);
    test.screen.shows("No session yet.");
    test.screen.write("one");
    test.screen.press("enter");
    parts.send("Working".to_string()).unwrap();
    test.screen.shows("Answer: Working");
    assert!(test.screen.has("Stop"));
    test.screen.shows("Effort low");
    assert!(!test.screen.can_click("Effort low"));

    // Enter puts the message into the queue, and the other key makes it a steer.
    test.screen.write("two");
    test.screen.shows("Queue");
    test.screen.press("enter");
    test.screen.shows("Queued: two");
    test.screen.write("three");
    test.screen.press("secondary-enter");
    test.screen.shows("Steers: three");
    assert_eq!(llm.requests.lock().unwrap().len(), 1);

    // A message that waits can come back to the input, go the other way, or go away.
    test.screen.click("Edit the waiting message two");
    test.screen
        .until("no waiting message", |screen| !screen.has("Queued: two"));
    test.screen.until("the text", |screen| says(screen, "two"));
    test.screen.write(" and more");
    test.screen.press("enter");
    test.screen.shows("Queued: two and more");
    test.screen.click("Queue the waiting message three");
    test.screen.shows("Queued: three");
    test.screen.click("Remove the waiting message three");
    test.screen
        .until("one message", |screen| !screen.has("three"));
    test.screen.click("Steer the waiting message two and more");
    test.screen.shows("Steers: two and more");

    // The turn is done: what waits starts the next one.
    drop(parts);
    test.screen.shows("You: two and more");
    test.screen.shows("Answer: Second.");
    assert!(!test.screen.has("Steers:"));

    // A turn that is stopped gives its messages back to the input.
    test.screen.write("x");
    test.screen.press("enter");
    test.screen.shows("Answer: Third");
    test.screen.write("later");
    test.screen.press("enter");
    test.screen.shows("Queued: later");
    test.screen.write("draft");
    test.screen.press("secondary-enter");
    test.screen.shows("Steers: draft");
    test.screen.write("still typing");
    test.screen.click("Stop");
    test.screen.shows("The turn was cancelled");
    test.screen
        .until("no waiting message", |screen| !screen.has("Queued:"));
    test.screen.until("the texts", |screen| {
        says(screen, "still typing\nlater\ndraft")
    });
    assert_eq!(
        llm.requests.lock().unwrap().len(),
        3,
        "nothing started a turn"
    );

    // In an empty input, the arrows go through what was sent.
    test.screen.press("secondary-a backspace");
    test.screen.press("up");
    test.screen
        .until("the last message", |screen| says(screen, "x"));
    test.screen.press("up");
    test.screen
        .until("the one before", |screen| says(screen, "two and more"));
    test.screen.press("down");
    test.screen
        .until("the last message", |screen| says(screen, "x"));
    test.screen.press("down");
    test.screen
        .until("an empty input", |screen| !says(screen, "x"));
    test.wait(async move { runtime.shutdown().await });

    // What was typed and not sent is still there in the next window.
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    // Only the rows in view are drawn. The first ones are above them.
    test.screen.shows("You: x");
    test.screen.write("not sent");
    test.wait(async move { runtime.shutdown().await });
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen
        .until("the draft", |screen| says(screen, "not sent"));
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn the_answers_to_a_request() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    let shell = |id: &str, command: &str| call(id, "shell", json!({"command": command}));
    let write = |id: &str| call(id, "write_file", json!({"path": "a.txt", "content": "x"}));
    let done = || Step::Reply(vec![text("Ok.")]);
    llm.push([
        Step::Reply(vec![shell("1", "echo one")]),
        Step::Reply(vec![shell("2", "echo one two"), shell("3", "ls -a")]),
        done(),
        Step::Reply(vec![write("4")]),
        done(),
        // The second session.
        Step::Reply(vec![write("5"), shell("6", "echo one")]),
        done(),
        // After the rule was removed.
        Step::Reply(vec![write("7")]),
        done(),
    ]);
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1200.0, 800.0);
    test.screen.set_in_front(true);
    test.screen.shows("No session yet.");
    test.screen.write("First");
    test.screen.press("enter");

    // For this session: the same command does not ask again.
    test.screen.shows("Tool shell, waits for you");
    test.screen.click("Always allow `echo one`");
    test.screen.shows("Tool shell, done echo one two");
    // A rejection with a word for the model.
    test.screen.shows("Tool shell, waits for you");
    test.screen.click("What to do in place of this");
    test.screen.write("use the list tool");
    test.screen.press("enter");
    test.screen.shows("Tool shell, failed ls -a");
    test.screen.shows("Answer: Ok.");
    let results = |llm: &FakeLlm| -> Vec<String> {
        let request = llm.last_request();
        let result = |message: &contract_llm::Message| match message {
            contract_llm::Message::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        };
        request.messages.iter().filter_map(result).collect()
    };
    let told = results(&llm).pop().unwrap();
    assert!(told.ends_with("says: use the list tool"), "{told}");

    // For the directory: the rule outlives the session.
    test.screen.write("Second");
    test.screen.press("enter");
    test.screen.shows("Tool write_file, waits for you");
    test.screen.click("Always allow write_file for");
    test.screen.click("this directory");
    test.screen.shows("Tool write_file, done Wrote a.txt +1 -0");
    test.screen.shows("s \u{b7} 20 in \u{b7} 2 out");

    // A new session of the directory: the file is written without a question, and the
    // rule of the other session does not count here.
    test.screen.press("secondary-n");
    test.screen.shows("What should the agent work on?");
    test.screen.write("Third");
    test.screen.press("enter");
    test.screen.shows("Tool write_file, done Wrote a.txt +1 -0");
    test.screen.shows("Tool shell, waits for you");
    test.screen.click("Approve");
    test.screen.shows("Tool shell, done echo one");
    test.screen.shows("Answer: Ok.");

    // The settings list the rule, and without it the question comes back.
    test.screen.press("secondary-,");
    test.screen.click("Permissions");
    test.screen.click("Read the rules again");
    test.screen.shows("Rule: Every call of write_file in ");
    let rule = row(
        &mut test.screen,
        "Remove the rule: Every call of write_file",
    );
    test.screen.click(&rule);
    test.screen.shows("No rule is kept for a directory.");
    test.screen.click("Close the settings");
    test.screen.press("secondary-n");
    test.screen.shows("What should the agent work on?");
    test.screen.write("Fourth");
    test.screen.press("enter");
    test.screen.shows("Tool write_file, waits for you");
    test.screen.click("Reject");
    test.screen.shows("Answer: Ok.");
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn the_model_and_the_mode_of_a_session() {
    use contract_agent::{Effort, ModelInfo};

    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    let model = |id: &str, efforts: &[&str]| ModelInfo {
        id: id.parse().unwrap(),
        context_window: Some(200_000),
        efforts: efforts.iter().map(|e| Effort(e.to_string())).collect(),
        images: Some(Vec::new()),
    };
    *llm.models.lock().unwrap() = vec![
        model("fake/default", &["low", "high"]),
        model("fake/plain", &[]),
        model("other/hidden", &[]),
    ];
    let write = |id: &str| call(id, "write_file", json!({"path": "a.txt", "content": "x"}));
    llm.push([
        Step::Reply(vec![write("1")]),
        Step::Reply(vec![text("Ok.")]),
        Step::Reply(vec![write("2")]),
        Step::Reply(vec![text("Again.")]),
    ]);
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1200.0, 800.0);
    test.screen.set_in_front(true);
    test.screen.shows("No session yet.");

    // The configured model and its first supported level are already selected.
    test.screen.shows("Effort low");
    test.screen.click("fake/default");
    test.screen.shows("fake/plain");
    assert!(!test.screen.can_click("Default model"));
    test.screen.write("OTHER");
    test.screen.shows("other/hidden");
    test.screen
        .until("provider search", |screen| !screen.has("fake/plain"));
    test.screen.click("Clear");
    test.screen.shows("fake/plain");
    test.screen.click("other");
    test.screen.shows("other/hidden");
    assert!(!test.screen.has("fake/plain"));
    test.screen.write("DEFAULT");
    test.screen.shows("No matching models");
    test.screen.click("All providers");
    test.screen.shows("fake/default");
    assert!(!test.screen.has("fake/plain"));
    test.screen.press("enter");
    assert!(!test.screen.can_click("Default effort"));
    test.screen.click("Effort low");
    test.screen.click("Set effort to high");
    test.screen.shows("Effort high");
    test.screen.click("Ask before changes");
    test.screen.click("Accept edits");
    test.screen.shows("Accept edits");
    test.screen.click("Message");
    test.screen.write("Write it");
    test.screen.press("enter");
    // The new session has all three: no question, and the model got the level.
    test.screen.shows("Tool write_file, done Wrote a.txt +1 -0");
    test.screen.shows("Answer: Ok.");
    let request = llm.last_request();
    assert_eq!(request.model.to_string(), "fake/default");
    assert_eq!(request.effort, Some(Effort("high".into())));
    test.screen.shows("Context in the input 11 of 200k");
    // The answer is there before the turn is done, and no model changes in a turn.
    test.screen.shows("s \u{b7} 20 in \u{b7} 2 out");

    // A model without levels has no shifter, and the level does not go with it.
    test.screen.click("fake/default");
    test.screen.click("fake/plain");
    test.screen
        .until("no levels", |screen| !screen.has("Effort high"));
    test.screen.shows("Now with fake/plain");
    // The mode can change in a session that is there.
    test.screen.click("Accept edits");
    test.screen.click("Ask before changes");
    test.screen.shows("Ask before changes");
    test.screen.click("Message");
    test.screen.write("Once more");
    test.screen.press("enter");
    test.screen.shows("Tool write_file, waits for you");
    test.screen.click("Approve");
    test.screen.shows("Answer: Again.");
    let request = llm.last_request();
    assert_eq!(
        (request.model.to_string().as_str(), request.effort),
        ("fake/plain", None)
    );
    test.wait(async move { runtime.shutdown().await });

    // The next window starts a new session with what was chosen last.
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.shows("Answer: Again.");
    test.screen.press("secondary-n");
    test.screen.shows("What should the agent work on?");
    assert!(test.screen.has("fake/plain") && test.screen.has("Ask before changes"));
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn the_selectors_apply_concrete_defaults() {
    use contract_agent::{Effort, ModelInfo};

    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    let model = |id: &str, efforts: &[&str]| ModelInfo {
        id: id.parse().unwrap(),
        context_window: None,
        efforts: efforts.iter().map(|e| Effort(e.to_string())).collect(),
        images: None,
    };
    *llm.models.lock().unwrap() = vec![
        model(
            "fake/default",
            &[
                "low",
                "medium",
                "high",
                "xhigh",
                "max",
                "ultra",
                "persistent",
            ],
        ),
        model("fake/other", &["low", "high"]),
    ];
    llm.push([
        Step::Reply(vec![text("First.")]),
        Step::Reply(vec![text("Second.")]),
    ]);
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1200.0, 800.0);
    test.screen.shows("Effort medium");
    test.screen.set_in_front(true);
    test.screen.click("Message");
    test.screen.write("One");
    test.screen.press("enter");
    test.screen.shows("Answer: First.");
    let request = llm.last_request();
    assert_eq!(
        (request.model.to_string(), request.effort),
        ("fake/default".into(), Some(Effort("medium".into())))
    );
    test.screen.shows("The turn is done.");

    // The three main gears are vertical. All other levels are reachable
    // directly in the same popover, without crowding the composer.
    assert!(!test.screen.can_click("Set effort to medium"));
    test.screen.click("Effort medium");
    test.screen.shows("Set effort to persistent");
    let low = test.screen.center("Set effort to low");
    let medium = test.screen.center("Set effort to medium");
    let high = test.screen.center("Set effort to high");
    let max = test.screen.center("Set effort to max");
    let xhigh = test.screen.center("Set effort to xhigh");
    let ultra = test.screen.center("Set effort to ultra");
    let persistent = test.screen.center("Set effort to persistent");
    assert_eq!((medium.0, max.0), (high.0, high.0));
    assert!(max.1 < high.1 && high.1 < medium.1);
    assert!(low.0 < medium.0 && xhigh.0 > high.0 && ultra.0 > max.0);
    assert!(persistent.0 == ultra.0 && persistent.1 < ultra.1);
    // Releasing outside the gate does not change the session.
    test.screen.drag(high, (high.0, persistent.1 - 65.));
    assert!(test.screen.has("Effort medium"));
    // Passing through High in a drag changes the session only on release.
    test.screen.drag(medium, max);
    test.screen.shows("Effort max");
    let changes = test
        .screen
        .text()
        .into_iter()
        .filter(|line| line.starts_with("Now with "))
        .count();
    assert_eq!(changes, 1);
    assert!(!test.screen.can_click("Set effort to high"));
    test.screen.click("Effort max");
    test.screen.press("down right escape");
    assert!(test.screen.can_click("Effort max"));
    test.screen.click("Effort max");
    test.screen.press("down right enter");
    test.screen.shows("Effort xhigh");
    test.screen.click("Effort xhigh");
    test.screen.press("end up enter");
    test.screen.shows("Effort high");
    // Release in the gap, just short of XHigh. Its magnet should catch the
    // handle even though the pointer never reached the button itself.
    test.screen.click("Effort high");
    let high = test.screen.center("Set effort to high");
    let xhigh = test.screen.center("Set effort to xhigh");
    test.screen
        .drag(high, (high.0 + (xhigh.0 - high.0) * 0.54, high.1));
    test.screen.shows("Effort xhigh");
    test.screen.click("Effort xhigh");
    test.screen.click("Set effort to persistent");
    test.screen
        .shows("Now with fake/default, effort persistent");
    test.screen.shows("Effort persistent");
    test.screen.click("fake/default");
    test.screen.click("fake/other");
    test.screen.shows("Now with fake/other, effort low");
    test.screen.shows("Effort low");
    test.screen.click("Effort low");
    test.screen.shows("Set effort to high");
    assert!(!test.screen.can_click("Set effort to max"));
    test.screen.press("escape");
    test.screen.click("Message");
    test.screen.write("Two");
    test.screen.press("enter");
    test.screen.shows("Answer: Second.");
    assert_eq!(llm.last_request().effort, Some(Effort("low".into())));
    test.wait(async move { runtime.shutdown().await });
}

/// A menu keeps the items that it opens with. So nobody can open the one with the
/// models before the agent has said what they are.
#[test]
fn the_menus_wait_for_their_items() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm {
        no_default_model: true,
        ..FakeLlm::default()
    };
    *llm.models.lock().unwrap() = vec![contract_agent::ModelInfo {
        id: "fake/late".parse().unwrap(),
        context_window: None,
        efforts: Vec::new(),
        images: Some(Vec::new()),
    }];
    let held = llm.hold_models.clone().try_lock_owned().unwrap();
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1200.0, 800.0);
    test.screen.shows("No session yet.");
    test.screen.shows("Choose model");
    assert!(!test.screen.can_click("Choose model"));
    // The agent of a new session is the default one, and it is not a menu.
    test.screen.shows("Agent default");
    assert!(!test.screen.can_click("Agent default"));
    // The mode has nothing to wait for.
    assert!(test.screen.can_click("Ask before changes"));
    // The page of the settings has the same menu.
    test.screen.click("Settings");
    test.screen.click("Models and accounts");
    test.screen.shows("Choose model");
    assert!(!test.screen.can_click("Choose the default model"));

    drop(held);
    test.screen.click("Choose the default model");
    test.screen.click("fake/late");
    test.screen.press("escape");
    test.screen.click("fake/late");
    assert!(!test.screen.can_click("Choose model"));
    test.screen.press("escape");
    assert!(says(&mut test.screen, "Agent default"));
    test.wait(async move { runtime.shutdown().await });
}

/// A `/` at the start of the input lists the commands above it. The user picks one,
/// and the text goes with it.
#[test]
fn a_command_after_a_slash() {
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

    // A new session lists them too. A click runs one and takes the text away.
    test.screen.click("Message");
    test.screen.write("/open the set");
    test.screen.until("the list of the commands", |screen| {
        screen.has("Command Open the settings")
    });
    test.screen.shows("Commands that fit");
    test.screen.click("Command Open the settings");
    test.screen.shows("Close the settings");
    test.screen.click("Close the settings");
    test.screen.until("no text of the command", |screen| {
        !screen.has("/open the set")
    });
    assert!(!test.screen.has("Commands that fit"));

    // A `/` that fits no command is a text, and Enter sends it.
    test.screen.click("Message");
    test.screen.write("/etc/hosts");
    assert!(!test.screen.has("Commands that fit"));
    test.screen.press("enter");
    test.screen.shows("Answer: The limit is 10.");

    // A session has the commands of the agent too, in the same list.
    test.screen.click("Message");
    test.screen.write("/summ");
    test.screen
        .until("the command of the conversation", |screen| {
            screen.has("Command Summarise the conversation for the model")
        });
    test.screen.press("enter");
    test.screen
        .shows("The model goes on from a summary of what is above");
    assert!(!test.screen.has("Commands that fit"));
    test.screen.click("Message");
    test.screen.write("Thanks");
    test.screen.press("enter");
    test.screen.shows("Answer: You are welcome.");
    let request = llm.last_request();
    // The summary, the message, and the agents that the model can give a task to.
    assert_eq!(request.messages.len(), 3);
    let first = format!("{:?}", request.messages[0]);
    assert!(
        first.contains("The user asked for the limit, which is 10."),
        "{first}"
    );
    let last = format!("{:?}", request.messages[2]);
    assert!(
        last.contains("The agents that you can give a task to with `task`"),
        "{last}"
    );

    // The arrow keys move over the list, whichever commands it has. The one that is
    // picked runs.
    test.screen.click("Message");
    test.screen.write("/plugin ui-t");
    test.screen.until("two commands of the agent", |screen| {
        screen
            .text()
            .iter()
            .filter(|said| said.starts_with("Command ") && said.contains("plugin ui-t"))
            .count()
            == 2
    });
    let listed: Vec<String> = test
        .screen
        .text()
        .into_iter()
        .filter(|said| said.starts_with("Command ") && said.contains("plugin ui-t"))
        .collect();
    let second = listed[1].trim_start_matches("Command ").to_string();
    let name = second.rsplit(' ').next().unwrap().to_string();
    let first = listed[0].trim_start_matches("Command ").to_string();
    let other = first.rsplit(' ').next().unwrap().to_string();
    test.screen.press("down");
    test.screen.press("enter");
    test.screen.until("the second one runs", |_| {
        active(&runtime, &name) == PluginState::Disabled
    });
    assert_eq!(active(&runtime, &other), PluginState::Active);
    assert!(!test.screen.has("Commands that fit"));

    // Escape leaves the list, and the text goes with it.
    test.screen.click("Message");
    test.screen.write("/plugin ui-t");
    test.screen
        .until("the list again", |screen| screen.has("Commands that fit"));
    test.screen.press("escape");
    assert!(!test.screen.has("Commands that fit"));
    assert!(!test.screen.has("/plugin ui-t"));
    test.wait(async move { runtime.shutdown().await });
}

/// A new session uses the default agent: there is no menu to choose another one.
#[test]
fn a_new_session_uses_the_default_agent() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    llm.push([Step::Reply(vec![text("It is in the reeds.")])]);
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1200.0, 800.0);
    // The composer says which agent works, and it is not a menu.
    test.screen.shows("Agent default");
    assert!(!test.screen.can_click("Agent default"));
    test.screen.click("Message");
    test.screen.write("Where is the heron?");
    test.screen.press("enter");
    test.screen.shows("Answer: It is in the reeds.");
    let tools: Vec<String> = llm
        .last_request()
        .tools
        .iter()
        .map(|t| t.name.clone())
        .collect();
    assert!(tools.contains(&"shell".to_string()), "{tools:?}");
    // The session says who works in it, and the next one begins with the same agent.
    assert!(says(&mut test.screen, "Agent default"));
    test.screen.press("secondary-n");
    test.screen.shows("What should the agent work on?");
    assert!(says(&mut test.screen, "Agent default"));
    assert!(!test.screen.can_click("Agent default"));
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn the_creative_agent_gets_plugin_tools() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![text("I cannot load plugins.")]),
        Step::Reply(vec![call("preview", "plugin_load", json!({
            "name": "demo",
            "code": "export const manifest = { name: 'demo', api: 1, requires: ['ui.registry'] }; export default ctx => ctx.require('ui.registry').addStatusItem({text: 'Demo running'});"
        }))]),
        Step::Reply(vec![text("I can load plugins.")]),
    ]);
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1200.0, 800.0);

    test.screen.click("Message");
    test.screen.write("Can you load plugins?");
    test.screen.press("enter");
    test.screen.shows("Answer: I cannot load plugins.");
    let request = llm.last_request();
    assert!(!request.tools.iter().any(|tool| tool.name == "plugin_load"));

    // A command starts the next new session with the creative agent.
    test.screen.press("secondary-n");
    test.screen.shows("What should the agent work on?");
    test.screen.press("secondary-shift-p");
    test.screen
        .until("commands", |screen| screen.has("Run a command"));
    test.screen.write("creative agent");
    test.screen.press("enter");
    test.screen
        .until("the choice", |screen| says(screen, "Agent creative"));
    test.screen.click("Message");
    test.screen.write("Can you load plugins?");
    test.screen.press("enter");
    test.screen.shows("Run this temporary plugin?");
    test.screen.shows("Check requested access");
    test.screen.click("Approve");
    test.screen.shows("Answer: I can load plugins.");
    test.screen.shows("Demo running");
    let request = llm.last_request();
    assert!(
        !request
            .tools
            .iter()
            .any(|tool| matches!(tool.name.as_str(), "shell" | "task" | "run_script"))
    );
    for name in [
        "plugin_permissions",
        "plugin_load",
        "plugin_read",
        "plugin_list",
        "plugin_logs",
        "plugin_save",
        "plugin_unload",
    ] {
        assert!(
            request.tools.iter().any(|tool| tool.name == name),
            "missing {name}"
        );
    }

    // The command was for that session only: the next one is the default agent.
    assert!(says(&mut test.screen, "Agent creative"));
    test.screen.press("secondary-n");
    test.screen.shows("What should the agent work on?");
    assert!(says(&mut test.screen, "Agent default"));
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn the_keys_and_the_models_in_the_settings() {
    use contract_agent::{Effort, ModelInfo};

    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    let model = |id: &str, efforts: &[&str]| ModelInfo {
        id: id.parse().unwrap(),
        context_window: None,
        efforts: efforts.iter().map(|e| Effort(e.to_string())).collect(),
        images: Some(Vec::new()),
    };
    *llm.models.lock().unwrap() = vec![
        model("fake/default", &["low", "high"]),
        model("fake/plain", &[]),
        model("fake/other", &[]),
    ];
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1200.0, 800.0);
    test.screen.set_in_front(true);
    test.screen.shows("No session yet.");

    test.screen.press("secondary-,");
    test.screen.click("Models and accounts");
    test.screen.shows("On This ");
    test.screen.shows("Provider fake: No key.");
    // A key goes to the agent, and does not stay on the screen. The field for it has
    // the keys as soon as it is there.
    test.screen.click("Add an API key for fake");
    test.screen.shows("New key of fake");
    test.screen.write(" sk-test ");
    test.screen.click("Save the key of fake");
    test.screen.shows("The key of fake is saved");
    test.screen
        .shows("Provider fake: API key in the file keys/fake");
    assert!(!test.screen.has("sk-test") && !test.screen.has("New key of fake"));
    test.screen.click("Remove the key of fake");
    test.screen.shows("Provider fake: No key.");
    let keys = llm.keys.lock().unwrap().clone();
    let expected = [("fake", Some("sk-test")), ("fake", None)];
    assert_eq!(
        keys,
        expected.map(|(provider, key)| (provider.to_string(), key.map(str::to_string)))
    );

    // A model that is switched off is not in the menu of the conversation.
    test.screen.click("List fake/plain in the menu");
    let file = dir.path().join("mh/config/window.toml");
    test.screen.until("the setting", |_| {
        let written = std::fs::read_to_string(&file).unwrap_or_default();
        written.contains("hidden = [\"fake/plain\"]")
    });
    test.screen.click("Close the settings");
    test.screen.click("fake/default");
    test.screen.shows("fake/default");
    assert!(!test.screen.has("fake/plain"));
    test.screen.press("escape");

    // The model of the next session is the same here and in the conversation.
    test.screen.press("secondary-,");
    test.screen.click("Models and accounts");
    test.screen.shows("Low reasoning effort");
    assert!(!test.screen.has("Default reasoning effort"));
    test.screen.click("Choose the default model");
    test.screen.click("fake/default");
    test.screen.click("High reasoning effort");
    test.screen.click("Close the settings");
    test.screen.shows("Effort high");
    // The composer shows the model. The status bar keeps the full name in Usage.
    test.screen.shows("Session usage, fake/default");
    let said = test.screen.text();
    assert_eq!(
        said.iter().filter(|said| *said == "fake/default").count(),
        1
    );
    test.screen.click("fake/default");
    test.screen.click("fake/other");
    test.screen.shows("Session usage, fake/other");
    test.screen
        .until("no levels", |screen| !screen.has("Effort high"));
    test.screen.press("secondary-,");
    test.screen.click("Models and accounts");
    test.screen.shows("fake/other");
    assert!(!test.screen.has("High reasoning effort"));
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn a_plugin_of_the_window_is_stopped_and_started() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    llm.push([Step::Reply(vec![text("Hello.")])]);
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.write("Hi");
    test.screen.press("enter");
    test.screen.shows("Context 11");
    let run = |test: &mut Test, command: &str| {
        test.screen.press("secondary-shift-p");
        test.screen
            .until("commands", |screen| screen.has("Run a command"));
        test.screen.write(command);
        test.screen.press("enter");
    };
    run(&mut test, "stop the plugin ui-status");
    test.screen
        .until("end of the item", |s| !s.has("Context 11"));
    // `Disabled` and not `Unclean`: no task and no Service was left.
    let state = || active(&runtime, "ui-status");
    test.screen
        .until("end", |_| state() == PluginState::Disabled);
    assert!(test.screen.has("Answer: Hello."));
    run(&mut test, "start the plugin ui-status");
    test.screen.shows("Context 11");
    assert_eq!(active(&runtime, "ui-status"), PluginState::Active);

    // Nobody could start this one again.
    test.screen.press("secondary-shift-p");
    test.screen.write("plugin ui-shell");
    test.screen.press("enter escape");
    assert_eq!(active(&runtime, "ui-shell"), PluginState::Active);

    // The whole window.
    let of = runtime.clone();
    test.wait(async move { of.disable("ui-shell").await })
        .unwrap();
    assert_eq!(test.screen.windows(), 0);
    assert_eq!(active(&runtime, "ui-shell"), PluginState::Disabled);
    assert_eq!(active(&runtime, "ui-chat"), PluginState::Pending);
    let of = runtime.clone();
    test.wait(async move { of.enable("ui-shell").await })
        .unwrap();
    assert_eq!(test.screen.windows(), 1);
    for name in UI {
        assert_eq!(active(&runtime, name), PluginState::Active, "{name}");
    }
    test.screen.click("Hi");
    test.screen.shows("Answer: Hello.");

    // The program stops when the user closes the window.
    assert!(test.closed.try_recv().is_err());
    test.screen.close();
    test.screen
        .until("message", |_| test.closed.try_recv().is_ok());
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn without_a_display_server() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::without_connection());
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &FakeLlm::default());
    let of = runtime.clone();
    let start = async move {
        for plugin in plugins {
            of.add(plugin).unwrap();
        }
        of.start().await.unwrap();
    };
    test.wait(start);
    let status = runtime.status().into_iter().find(|p| p.name == "ui-shell");
    let status = status.unwrap();
    assert_eq!(status.state, PluginState::Failed);
    let error = status.error.unwrap();
    assert!(error.contains("cannot open a window"), "{error}");
    assert_eq!(test.screen.windows(), 0);
    assert_eq!(active(&runtime, "agent-default"), PluginState::Active);
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn a_directory_for_a_new_session() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("only-here.txt"), "").unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    let list = || Step::Reply(vec![call("c", "list_dir", json!({}))]);
    llm.push([list(), Step::Reply(vec![text("Seen.")])]);
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.click("Choose the directory");
    test.screen.write(project.join("nope").to_str().unwrap());
    // Enter goes on to the message.
    test.screen.press("enter");
    test.screen.write("Look");
    test.screen.press("enter");
    test.screen.shows("the working directory cannot be used");
    // The message is still there. Only the directory has to be corrected.
    test.screen.click("Choose the directory");
    test.screen.press("secondary-a");
    test.screen.write(project.to_str().unwrap());
    test.screen.press("enter");
    test.screen.press("enter");
    test.screen.shows("Answer: Seen.");
    let seen = format!("{:?}", llm.last_request().messages);
    assert!(seen.contains("only-here.txt"), "{seen}");
    let real = std::fs::canonicalize(&project).unwrap();
    test.screen.shows(&format!("Directory {}", real.display()));

    // The next session can take the same one from the ones of before.
    test.screen.click("New session");
    test.screen.click("Choose the directory");
    test.screen.press("secondary-a");
    test.screen.press("backspace");
    test.screen.click(&format!("Recent {}", real.display()));
    test.screen
        .until("a closed panel", |screen| !screen.has("Recent "));
    test.screen.click("Choose the directory");
    test.screen.until("the same path", |screen| {
        says(screen, real.to_str().unwrap())
    });
    test.wait(async move { runtime.shutdown().await });
}

/// A daemon has no directory. The user walks to one on the machine of the agent.
#[test]
fn a_walk_through_the_directories_of_a_server() {
    let dir = tempfile::tempdir().unwrap();
    let dir = std::fs::canonicalize(dir.path()).unwrap();
    for name in ["code/first", "code/second/src", "code/.git", "music"] {
        std::fs::create_dir_all(dir.join("files").join(name)).unwrap();
    }
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    llm.push([Step::Reply(vec![text("Hello.")])]);
    let addr = free_addr();
    let mut paths = Paths::under(&dir.join("server/mh"));
    std::fs::create_dir_all(&paths.config).unwrap();
    std::fs::write(paths.config.join("token"), format!("{TOKEN}\n")).unwrap();
    let block = format!("[plugin.rpc-server]\nbind = \"{addr}\"\n");
    let profile = format!("[profile]\nextends = \"server\"\n{block}");
    std::fs::write(paths.config.join("server.toml"), profile).unwrap();
    let profiles = Profiles {
        builtin: BUILT_IN_PROFILES,
        dir: std::mem::take(&mut paths.config),
    };
    paths.config = profiles.dir.clone();
    let profile = profiles.read("server").unwrap();
    let host = Host::new(paths, dir.clone(), Runtime::new()).without_directory();
    let wanted = |name: &str| !name.starts_with("llm-");
    let mut plugins = build(&Table::built_in(), &profile, &host, wanted).unwrap();
    plugins.push(Arc::new(llm.clone()));
    let server = test.wait(launch(host.runtime, plugins)).unwrap();

    let (runtime, plugins) = remote(&test, &dir, addr);
    let client = test.wait(launch(runtime, plugins)).unwrap();
    // It is the first session, so the browser is open, in the home directory.
    let home = std::fs::canonicalize(std::env::home_dir().unwrap()).unwrap();
    test.screen.shows(&format!("In {}", home.display()));
    let field = |test: &mut Test, text: &str| {
        test.screen.click("Directory");
        test.screen.press("secondary-a");
        test.screen.write(text);
    };
    // A part of a name shows what fits.
    let files = dir.join("files");
    field(&mut test, &format!("{}/co", files.display()));
    test.screen.shows("Open code");
    assert!(!test.screen.has("Open music"));
    test.screen.click("Open code");
    test.screen.shows("Open first");
    assert!(!test.screen.has("Open .git"));
    test.screen.click("Open second");
    test.screen.shows("Open src");
    test.screen.click("Up");
    test.screen.shows("Open first");
    test.screen.click("Up");
    test.screen.shows("Open music");
    field(&mut test, &format!("{}/nope/x", files.display()));
    test.screen.shows("the working directory cannot be used");
    field(&mut test, &format!("{}/code/second", files.display()));
    test.screen.shows("Open src");
    // The focus goes to the message.
    test.screen.click("Use this directory");
    assert!(!test.screen.has("Open src"));
    test.screen.write("Hi");
    test.screen.press("enter");
    test.screen.shows("Answer: Hello.");
    let chosen = files.join("code/second");
    test.screen
        .shows(&format!("Directory {}", chosen.display()));
    // The next session begins with the same one.
    test.screen.click("New session");
    test.screen.shows(&chosen.display().to_string());
    assert!(!test.screen.has("Open src"));
    test.wait(async move { client.shutdown().await });
    test.wait(async move { server.shutdown().await });
}

/// The client of the profile `remote`, connected to `addr`.
/// Two clients of one server: this window, and somebody else.
#[test]
fn the_list_follows_the_other_clients() {
    use contract_agent::{Answer, SessionEvent, SessionItem};
    use futures_util::StreamExt as _;

    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let mut test = Test::new(Screen::new());
    let addr = free_addr();
    let llm = FakeLlm::default();
    let write = call("c", "write_file", json!({"path": "a.txt", "content": "x"}));
    llm.push([
        Step::Reply(vec![write]),
        Step::Reply(vec![text("Written.")]),
    ]);
    let mut server = rpc_server(dir, addr, "agent.service\", \"ui.feed");
    server.push(Arc::new(contrib_core::ContribCore));
    server.push(Arc::new(approval_default::ApprovalDefault));
    let (of, for_app) = (dir.to_path_buf(), llm.clone());
    let app = test.wait(async move { app(&of, for_app, server).await });
    let (runtime, plugins) = remote(&test, dir, addr);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1200.0, 800.0);
    test.screen.set_in_front(true);
    test.screen.shows("Connected");
    test.screen.shows("No session yet.");

    // The other client starts something that needs an answer. Nobody refreshes.
    let agent = app.agent.clone();
    let (session, approval) = test.wait(async move {
        let session = agent.create_session(common::opts(), key("other")).await;
        let session = session.unwrap();
        let input = common::input("From elsewhere");
        let prompt = agent.prompt_now(session.clone(), input, key("p"));
        prompt.await.unwrap();
        let mut events = agent.subscribe(session.clone(), None).await.unwrap();
        loop {
            if let Some(SessionItem::Durable {
                event: SessionEvent::ApprovalRequested { approval, .. },
                ..
            }) = events.next().await
            {
                return (session, approval);
            }
        }
    });
    test.screen.shows("From elsewhere, waits for you");
    test.screen
        .shows("From elsewhere: A call waits for your answer.");

    // A name from the other client arrives here, and one from here arrives there.
    let (agent, id) = (app.agent.clone(), session.clone());
    test.wait(async move {
        let name = Some("Named there".to_string());
        agent.rename_session(id, name).await.unwrap();
    });
    test.screen.shows("Named there, waits for you");
    test.screen.click("Actions for Named there");
    test.screen.click("Rename");
    test.screen.press("secondary-a");
    test.screen.write("Named here");
    test.screen.press("enter");
    test.screen.shows("Named here, waits for you");
    let title = |test: &mut Test| {
        let agent = app.agent.clone();
        let listed = test.wait(async move { agent.list_sessions(None, 10).await.unwrap() });
        let first = listed.sessions.into_iter().next();
        first.map(|info| (info.title, info.archived))
    };
    assert_eq!(title(&mut test), Some(("Named here".to_string(), false)));

    // It cannot be deleted while it runs, and the window says why.
    test.screen.click("Actions for Named here");
    test.screen.click("Delete");
    test.screen.click("Delete Named here for good");
    test.screen.shows("The session was not deleted");
    assert!(test.screen.has("Named here, waits for you"));
    // The user is in another program when the turn ends: the system says it.
    test.screen.set_in_front(false);
    let (agent, id) = (app.agent.clone(), session.clone());
    test.wait(async move {
        let answer = agent.respond(id, approval, Answer::approve());
        answer.await.unwrap();
    });
    test.screen.shows("Named here, unread");
    let shown = test.notification();
    let (heading, body, _) = shown;
    assert_eq!(
        (heading.as_str(), body.as_str()),
        ("Named here", "The turn is done.")
    );
    test.screen.set_in_front(true);

    // Archived here, restored there, deleted there.
    test.screen.click("Actions for Named here");
    test.screen.click("Archive");
    test.screen.shows("1 archived session");
    assert_eq!(title(&mut test), Some(("Named here".to_string(), true)));
    let (agent, id) = (app.agent.clone(), session.clone());
    test.wait(async move { agent.set_archived(id, false).await.unwrap() });
    test.screen.shows("Named here, unread");
    assert!(!test.screen.has("archived session"));
    test.screen.click("Named here, unread");
    test.screen.shows("Answer: Written.");
    let (agent, id) = (app.agent.clone(), session);
    test.wait(async move { agent.delete_session(id).await.unwrap() });
    test.screen.shows("No session yet.");
    // The conversation of the deleted session is gone too.
    test.screen
        .until("a new session", |screen| !screen.has("Answer: Written."));
    assert_eq!(title(&mut test), None);
    test.wait(async move { runtime.shutdown().await });
    test.wait(app.stop());
}

#[test]
fn a_window_for_a_server() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let mut test = Test::new(Screen::new());
    let addr = free_addr();
    let llm = FakeLlm::default();
    llm.push([Step::Reply(vec![text("Hello.")])]);
    let count = Arc::new(AtomicUsize::new(0));
    let counter = {
        let count = count.clone();
        let manifest = Manifest::new("counter").requires::<dyn UiRegistry>();
        plugin(manifest, move |ctx| {
            let count = count.clone();
            async move {
                let registry = ctx.require::<dyn UiRegistry>()?;
                let item = |n: usize| {
                    DataContribution::StatusItem(StatusItem {
                        text: format!("Count {n}"),
                        action: None,
                    })
                };
                let never = ctx.callback(|_: Action| async { Ok(None) });
                let shown = registry.add(&ctx, item(0), never)?;
                let changer = registry.clone();
                let on_action = ctx.callback(move |action: Action| {
                    assert!(action.session.is_some(), "the user looks at a session");
                    let n = count.fetch_add(1, Ordering::SeqCst) + 1;
                    let result = changer.update(&shown, item(n));
                    async move { result.map(|()| None).map_err(|e| e.to_string()) }
                });
                let command = Command {
                    name: None,
                    title: "Count one more".into(),
                    shortcut: Some("secondary-shift-u".into()),
                    action: Action::new("count"),
                };
                registry.add(&ctx, DataContribution::Command(command), on_action)?;
                Ok(())
            }
        })
    };
    let export = "agent.service\", \"ui.feed";
    let mut server = rpc_server(dir, addr, export);
    server.push(Arc::new(contrib_core::ContribCore));
    server.push(counter);
    // `remote` has `ui-auth` too, which needs `AuthService`. It is not exported.
    let (of, for_app) = (dir.to_path_buf(), llm.clone());
    let app = test.wait(async move { app(&of, for_app, server).await });
    let proxy = test.wait(async move { Proxy::start(addr).await });

    let (runtime, plugins) = remote(&test, dir, proxy.addr);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    for name in UI {
        assert_eq!(active(&runtime, name), PluginState::Active, "{name}");
    }
    test.screen.shows("Connected");
    test.screen.shows("Count 0");
    test.screen.write("Hi");
    test.screen.press("enter");
    test.screen.shows("Answer: Hello.");

    // Another client.
    let agent = app.agent.clone();
    llm.push([Step::Reply(vec![text("Other.")])]);
    test.wait(async move {
        let session = agent.create_session(common::opts(), key("other")).await;
        let input = common::input("From elsewhere");
        agent
            .prompt_now(session.unwrap(), input, key("p"))
            .await
            .unwrap();
    });
    test.screen.shows("From elsewhere");

    // A command of the server, by its shortcut.
    test.screen.press("secondary-shift-u");
    test.screen.shows("Count 1");
    assert_eq!(count.load(Ordering::SeqCst), 1);

    test.screen.write("half a sen");
    test.screen.shows("half a sen");
    proxy.cut();
    test.screen.shows("Reconnecting");
    assert!(test.screen.has("half a sen"));
    test.screen.write("tence");
    // A prompt that cannot arrive is not lost.
    test.screen.press("enter");
    test.screen.shows("was not sent");
    // The server goes on.
    let agent = app.agent.clone();
    llm.push([Step::Reply(vec![text("Other.")])]);
    test.wait(async move {
        let session = agent.create_session(common::opts(), key("third")).await;
        let input = common::input("During the cut");
        agent
            .prompt_now(session.unwrap(), input, key("q"))
            .await
            .unwrap();
    });
    proxy.restore();
    test.screen.shows("Connected");
    test.screen.shows("During the cut");
    assert!(test.screen.has("half a sentence"));
    assert!(test.screen.has("Answer: Hello."));
    assert!(test.screen.has("Count 1"));
    test.screen.press("secondary-shift-u");
    test.screen.shows("Count 2");
    llm.push([Step::Reply(vec![text("It arrived.")])]);
    test.screen.press("enter");
    test.screen.shows("Answer: It arrived.");
    assert!(test.screen.has("You: half a sentence"));

    test.wait(async move { runtime.shutdown().await });
    test.wait(app.stop());
}

/// `ui-auth` with a browser that signs in at `provider`.
fn ui_auth(provider: &Provider, dir: &Path) -> Arc<dyn Plugin> {
    let provider_ = provider.clone();
    let siwc = provider.siwc(dir).with_browser(move |url| {
        let fields = [("code", "c"), ("client_id", "issued")];
        provider_.browser(&url, &fields);
        async { Ok(()) }
    });
    Arc::new(UiAuth::new(siwc))
}

fn files_with(dir: &Path, text: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files_with(&path, text));
        } else if String::from_utf8_lossy(&std::fs::read(&path).unwrap()).contains(text) {
            found.push(path);
        }
    }
    found
}

/// Without the plugins that have views on the right side and at the bottom.
fn only_the_conversation(plugins: Plugins) -> Plugins {
    let more = ["ui-review", "ui-files", "ui-terminal", "ui-tasks"];
    more.into_iter().fold(plugins, without)
}

fn without(plugins: Plugins, name: &str) -> Plugins {
    let mut plugins = plugins;
    plugins.retain(|plugin| plugin.manifest().name != name);
    plugins
}

#[test]
fn a_sign_in_on_both_kinds_of_client() {
    let dir = tempfile::tempdir().unwrap();
    let addr = free_addr();
    for is_remote in [false, true] {
        let mut test = Test::new(Screen::new());
        let provider = test.wait(Provider::start());
        let name = if is_remote { "client" } else { "desktop" };
        let own = dir.path().join(name);
        let data = Paths::under(&own.join("mh")).data;
        std::fs::create_dir_all(&data).unwrap();
        let server_dir = dir.path().join("server-data");
        std::fs::create_dir_all(&server_dir).unwrap();
        let server = is_remote.then(|| {
            let export = "agent.service\", \"auth.service";
            let mut server = rpc_server(dir.path(), addr, export);
            let siwc = provider.siwc(&server_dir);
            server.push(Arc::new(AuthSiwc::new(server_dir.clone(), siwc)));
            let of = dir.path().to_path_buf();
            test.wait(async move { app(&of, FakeLlm::default(), server).await })
        });
        let (runtime, plugins) = match is_remote {
            true => remote(&test, dir.path(), addr),
            false => test.plugins(&own, "desktop", &FakeLlm::default()),
        };
        // The same plugin for both.
        let mut plugins = without(plugins, "ui-auth");
        plugins.push(ui_auth(&provider, &data));
        let auth = Arc::new(Mutex::new(None));
        let cell = auth.clone();
        let manifest = Manifest::new("probe").requires::<dyn AuthService>();
        plugins.push(plugin(manifest, move |ctx| {
            let cell = cell.clone();
            async move {
                *cell.lock().unwrap() = Some(ctx.require::<dyn AuthService>()?);
                Ok(())
            }
        }));
        let runtime = test.wait(launch(runtime, plugins)).unwrap();
        let auth: Arc<dyn AuthService> = auth.lock().unwrap().take().unwrap();
        test.screen.press("secondary-shift-p");
        test.screen.write("sign in with");
        test.screen.press("enter");
        let account = test.wait(async move {
            loop {
                let status = auth.status(ProviderId::new("openai")).await.unwrap();
                match status {
                    Some(account) => return account,
                    None => tokio::time::sleep(Duration::from_millis(10)).await,
                }
            }
        });
        assert_eq!(account.email.as_deref(), Some("a@b"));
        let here = files_with(&own, "the-refresh-token").len();
        let there = files_with(&server_dir, "the-refresh-token").len();
        match is_remote {
            true => {
                assert_eq!((here, there), (0, 1));
                assert!(files_with(&own, "the-access-token").is_empty());
                // Only the name of this installation stays here.
                assert_eq!(files_with(&own, "issued").len(), 1);
            }
            false => assert_eq!((here, there), (1, 0)),
        }
        test.wait(async move { runtime.shutdown().await });
        if let Some(server) = server {
            test.wait(server.stop());
        }
    }
}

/// The same directory of a plugin works on the desktop and on a server.
#[test]
fn a_plugin_in_typescript_on_both_kinds_of_program() {
    const WORD_COUNT: &str = include_str!("../../../js/examples/word-count/index.ts");
    for is_remote in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let mut test = Test::new(Screen::new());
        let llm = FakeLlm::default();
        llm.push([
            Step::Reply(vec![
                call("1", "word_count", json!({ "text": "one two three" })),
                call("2", "word_count", json!({ "text": "x".repeat(100_001) })),
            ]),
            Step::Reply(vec![text("Counted.")]),
            Step::Reply(vec![call("3", "word_count", json!({"text": "a b"}))]),
            Step::Reply(vec![text("Counted again.")]),
        ]);
        let agent = if is_remote { "server" } else { "." };
        let config = Paths::under(&dir.join(agent).join("mh")).config;
        let plugin = config.join("plugins/word-count");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(plugin.join("index.ts"), WORD_COUNT).unwrap();
        let grant = "[plugin.js-host.grants.word-count]\nevents = ['tool.before']\n";

        let mut running = Vec::new();
        if is_remote {
            let addr = free_addr();
            let block = format!("[plugin.rpc-server]\nbind = \"{addr}\"\n");
            let profile = format!("[profile]\nextends = \"server\"\n{block}{grant}");
            std::fs::write(config.join("server.toml"), profile).unwrap();
            std::fs::write(config.join("token"), format!("{TOKEN}\n")).unwrap();
            let (runtime, plugins) = test.plugins(&dir.join(agent), "server", &llm);
            running.push(test.wait(launch(runtime, plugins)).unwrap());
            let (runtime, plugins) = remote(&test, dir, addr);
            running.push(test.wait(launch(runtime, plugins)).unwrap());
            test.screen.shows("Connected");
        } else {
            std::fs::write(
                config.join("desktop.toml"),
                format!("[profile]\nextends = 'desktop'\n{grant}"),
            )
            .unwrap();
            let (runtime, plugins) = test.profile(dir, "desktop", &llm);
            running.push(test.wait(launch(runtime, plugins)).unwrap());
            test.screen.click("Show Word count");
            test.screen.shows("Reset count");
            test.screen.click("Hide the bottom panel");
            test.screen.click("New conversation");
        }
        test.screen.shows("New session");
        test.screen.write("Count");
        test.screen.press("enter");
        test.screen.shows("Answer: Counted.");
        let results = llm.last_request().messages;
        let results: Vec<_> = results
            .iter()
            .filter_map(|message| match message {
                contract_llm::Message::ToolResult { content, .. } => Some(content.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(results[0], "3");
        assert!(results[1].contains("the text is too long"), "{results:?}");

        test.screen.shows("3 words");
        test.screen.press("secondary-j");
        test.screen.click("Word count");
        test.screen
            .shows("Counted across all sessions since the last reset.");
        test.screen.click("Reset count");
        test.screen.until("panel and status updated", |screen| {
            screen
                .text()
                .iter()
                .filter(|line| *line == "0 words")
                .count()
                == 2
        });
        assert!(!test.screen.has("3 words"));
        test.screen.press("secondary-j");
        test.screen.click("Message");
        test.screen.write("Count again");
        test.screen.press("enter");
        test.screen.shows("Answer: Counted again.");
        test.screen.shows("2 words");
        test.screen.press("secondary-shift-p");
        test.screen
            .until("commands", |screen| screen.has("Run a command"));
        test.screen.write("forget the counted");
        test.screen.press("enter");
        test.screen.shows("0 words");
        for runtime in running.into_iter().rev() {
            test.wait(async move { runtime.shutdown().await });
        }
    }
}
