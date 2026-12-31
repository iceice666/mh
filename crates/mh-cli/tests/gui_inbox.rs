//! The native profile makes decisions in the inbox without opening a review.
mod common;
#[path = "common/window.rs"]
mod window;

use common::{FakeLlm, Step, call, text};
use mh_cli::launch;
use serde_json::json;
use ui_native_api::testing::Screen;
use window::Test;

#[test]
fn snoozing_is_local_and_a_decision_is_for_one_call() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    let command = |id: &str| {
        Step::Reply(vec![call(
            id,
            "shell",
            json!({"command": "echo inbox-check"}),
        )])
    };
    llm.push([
        command("one"),
        command("two"),
        Step::Reply(vec![text("Finished the checks.")]),
    ]);
    let (runtime, plugins) = test.plugins(dir.path(), "native", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1200., 900.);
    test.screen.shows("All caught up");
    test.screen.click("New conversation");
    test.screen.shows("New session");
    test.screen.write("Test the app");
    test.screen.press("enter");
    test.screen.shows("Tool shell, waits for you");
    test.screen.press("secondary-i");
    test.screen.shows("Allow shell?");
    test.screen.shows("echo inbox-check");
    test.screen.press("enter");
    test.screen.click("Snooze 15 min");
    test.screen.shows("All caught up");
    test.screen.click("Snoozed");
    test.screen.shows("Returns in");
    test.screen.click("Bring back");
    test.screen.shows("Nothing snoozed");
    test.screen.click("Needs You");
    test.screen.click("Allow once");
    test.screen.until("the next command", |_| {
        llm.last_request()
            .messages
            .iter()
            .any(|message| matches!(message, contract_llm::Message::ToolResult { .. }))
    });
    test.screen.click("Reject");
    test.screen.shows("All caught up");
    test.screen.click("Catch up on 1");
    test.screen.shows("Finished the checks.");
    test.screen.click("Mark read");
    test.screen.shows("You’re up to date");
    test.screen.click("Mission Control");
    test.screen.click("Pin session");
    test.screen.click("Unpin session");
    test.screen.click("Mark done");
    test.screen.shows("No open work");
    test.screen.resize(520., 740.);
    test.screen.click("Show Needs You");
    test.screen.shows("All caught up");
    test.screen.click("Show the left sidebar");
    test.screen.shows("Search the sessions");
    test.screen.press("escape");
    test.screen.shows("Show the left sidebar");
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn inbox_drafts_and_questions_are_independent_of_chat() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![call("question", "ask_user", json!({
            "question":"Which targets?", "options":[{"label":"Mac"},{"label":"Linux"}], "multiple": true
        }))]),
        Step::Reply(vec![call("name", "ask_user", json!({"question":"Which package?"}))]),
        Step::Reply(vec![text("Targets configured.")]),
    ]);
    let (runtime, plugins) = test.plugins(dir.path(), "native", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1200., 900.);
    test.screen.shows("All caught up");
    test.screen.press("secondary-n");
    test.screen.shows("New session");
    test.screen.write("Configure the build");
    test.screen.press("enter");
    test.screen.shows("Question: Which targets?");
    test.screen.click("Show inbox");
    test.screen.click("Mac");
    test.screen.click("Linux");
    test.screen.click("Send answer");
    test.screen.shows("Which package?");
    test.screen.click("Write an answer");
    test.screen.write("jk-core");
    test.screen.click("Send answer");
    test.screen.shows("All caught up");
    test.screen.click("Show conversation");
    test.screen.shows("Answer: Targets configured.");
    let request = llm.last_request();
    let messages = format!("{:?}", request.messages);
    assert!(messages.contains("jk-core") && messages.contains("Mac") && messages.contains("Linux"));
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn a_child_request_can_be_handled_without_opening_its_parent() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    let task = json!({"agent":"default", "task":"Check the build"});
    llm.push([
        Step::Reply(vec![call("1", "task", task)]),
        Step::Reply(vec![call(
            "c",
            "shell",
            json!({"command":"echo child-check"}),
        )]),
        Step::Reply(vec![text("Child finished.")]),
        Step::Reply(vec![text("Parent finished.")]),
    ]);
    let (runtime, plugins) = test.plugins(dir.path(), "native", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1100., 850.);
    test.screen.shows("All caught up");
    test.screen.click("New conversation");
    test.screen.click("Message");
    test.screen.write("Delegate it");
    test.screen.press("enter");
    window::row(&mut test.screen, "Check the build");
    test.screen.press("secondary-i");
    test.screen.shows("echo child-check");
    test.screen.shows("Subtask of Delegate it");
    test.screen.click("Allow once");
    test.screen.shows("All caught up");
    test.screen.click("Show conversation");
    test.screen.shows("Answer: Parent finished.");
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn a_remote_inbox_answers_the_server() {
    use common::remote::{TOKEN, free_addr, rpc_server};
    use std::sync::Arc;
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let addr = free_addr();
    let server = dir.path().join("server");
    std::fs::create_dir_all(&server).unwrap();
    let mut plugins = rpc_server(&server, addr, "agent.service\", \"ui.feed");
    plugins.push(Arc::new(contrib_core::ContribCore));
    plugins.push(Arc::new(tool_ask::ToolAsk));
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![call(
            "q",
            "ask_user",
            json!({"question":"Where to deploy?"}),
        )]),
        Step::Reply(vec![text("Remote configured.")]),
    ]);
    let app = test.wait(async move { common::app(&server, llm, plugins).await });
    let config = mh_profile::Paths::under(&dir.path().join("mh")).config;
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("token"), TOKEN).unwrap();
    std::fs::write(
        config.join("native-remote.toml"),
        format!(
            "[profile]\nextends = \"native-remote\"\n[plugin.rpc-client]\nurl = \"ws://{addr}\"\n"
        ),
    )
    .unwrap();
    let (runtime, mut plugins) = test.plugins(dir.path(), "native-remote", &FakeLlm::default());
    plugins.pop();
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1050., 810.);
    test.screen.shows("Connected");
    test.screen.click("New conversation");
    test.screen.click("Message");
    test.screen.write("Deploy it");
    test.screen.press("enter");
    test.screen.shows("Question: Where to deploy?");
    test.screen.press("secondary-i");
    test.screen.click("Write an answer");
    test.screen.write("staging");
    test.screen.click("Send answer");
    test.screen.shows("All caught up");
    test.screen.click("Show conversation");
    test.screen.shows("Answer: Remote configured.");
    test.wait(async move {
        runtime.shutdown().await;
        app.stop().await;
    });
}

#[test]
fn navigation_moves_between_requests_and_never_sends_one() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![call("c", "shell", json!({"command":"echo pending"}))]),
        Step::Reply(vec![call(
            "q",
            "ask_user",
            json!({"question":"Choose a target"}),
        )]),
    ]);
    let (runtime, plugins) = test.plugins(dir.path(), "native", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1100., 850.);
    test.screen.shows("All caught up");
    for (title, waiting) in [
        ("Run it", "Tool shell, waits for you"),
        ("Ask me", "Question: Choose a target"),
    ] {
        test.screen.press("secondary-n");
        test.screen.click("Message");
        test.screen.write(title);
        test.screen.press("enter");
        test.screen.shows(waiting);
    }
    test.screen.press("secondary-i");
    test.screen.click("Inspect Ask me");
    test.screen.click("Write an answer");
    test.screen.write("jk-draft");
    test.screen.click("Inspect Ask me");
    test.screen.press("j");
    test.screen.shows("Allow shell?");
    test.screen.press("enter");
    test.screen.press("k");
    test.screen.shows("jk-draft");
    test.screen.click("Inspect Run it");
    test.screen.shows("Allow shell?");
    test.wait(async move { runtime.shutdown().await });
}
