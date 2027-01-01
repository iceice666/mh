//! The settings page for the roles that the user writes in files.

mod common;
#[path = "common/window.rs"]
mod window;

use common::{FakeLlm, Step, text};
use contract_agent::ModelInfo;
use mh_cli::launch;
use ui_native_api::testing::Screen;
use window::Test;

fn model(id: &str) -> ModelInfo {
    ModelInfo {
        id: id.parse().unwrap(),
        context_window: None,
        efforts: Vec::new(),
        images: Some(Vec::new()),
    }
}

#[test]
fn the_settings_page_saves_and_removes_a_role() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    *llm.models.lock().unwrap() = vec![model("fake/default"), model("fake/other")];
    // The turn of the session below needs an answer.
    llm.push([Step::Reply(vec![text("Reviewed.")])]);
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1200.0, 800.0);

    test.screen.click("Settings");
    test.screen.click("Roles");
    test.screen.shows("No role in agents/ yet.");

    // A new role: a name, what it is for, and what it is told.
    test.screen.click("New role");
    test.screen.click("Id of the role");
    test.screen.write("reviewer");
    test.screen.click("Description of the role");
    test.screen.write("Reviews a change before it goes out.");
    test.screen.click("Prompt of the role");
    test.screen
        .write("You review changes and say what is wrong.");
    test.screen.click("Save role");
    test.screen.shows("Role reviewer");
    let file = dir.path().join("mh/config/agents/reviewer.md");
    let written = std::fs::read_to_string(&file).unwrap();
    assert!(
        written.contains("description = \"Reviews a change before it goes out.\""),
        "{written}"
    );
    assert!(!written.contains("tools"), "{written}");
    assert!(
        written.contains("You review changes and say what is wrong."),
        "{written}"
    );

    // A role with a model of its own, and with only some of the tools.
    test.screen.click("New role");
    test.screen.click("Id of the role");
    test.screen.write("watcher");
    test.screen.click("Description of the role");
    test.screen.write("Watches the files.");
    test.screen
        .click("Model of the role: the model of the session");
    test.screen.click("fake/other");
    // The list of the tools needs room below the rows of the form.
    test.screen.resize(1200.0, 1600.0);
    test.screen.click("Choose tools");
    test.screen
        .until("the tools", |screen| screen.has("Use the tool read_file"));
    test.screen.click("Use the tool read_file");
    test.screen.click("Prompt of the role");
    test.screen.write("You watch the files.");
    test.screen.click("Save role");
    test.screen.shows("Role watcher");
    let watcher = std::fs::read_to_string(dir.path().join("mh/config/agents/watcher.md")).unwrap();
    assert!(watcher.contains("model = \"fake/other\""), "{watcher}");
    assert!(watcher.contains("tools = ["), "{watcher}");
    assert!(!watcher.contains("\"read_file\""), "{watcher}");

    // The form says what a role may not be.
    test.screen.click("New role");
    test.screen.click("Id of the role");
    test.screen.write("default");
    test.screen.click("Description of the role");
    test.screen.write("Another default.");
    test.screen.click("Prompt of the role");
    test.screen.write("You are not allowed.");
    test.screen.click("Save role");
    test.screen
        .shows("`default` is an agent that a plugin registered");
    test.screen.click("Cancel");
    test.screen.shows("Role reviewer");

    // Editing shows what is in the file. The form is left as it was.
    test.screen.click("Edit reviewer");
    test.screen.shows("Reviews a change before it goes out.");
    test.screen.click("Cancel");
    test.screen.shows("Role reviewer");

    // A session of the agent names the role to the model that gives tasks.
    test.screen.press("escape");
    test.screen.click("Message");
    test.screen.write("What can you give work to?");
    test.screen.press("enter");
    test.screen.shows("Answer: Reviewed.");
    let messages = llm.last_request().messages;
    let note = match messages.last() {
        Some(contract_llm::Message::User { text, .. }) => text.clone(),
        other => panic!("no note at the end: {other:?}"),
    };
    assert!(
        note.contains("- reviewer: Reviews a change before it goes out."),
        "{note}"
    );

    // Removing them asks once more, and takes the files with them.
    test.screen.click("Settings");
    test.screen.click("Roles");
    test.screen.shows("Role reviewer");
    test.screen.shows("Role watcher");
    test.screen.click("Remove reviewer");
    test.screen.click("Remove reviewer for good");
    test.screen
        .until("no reviewer", |screen| !screen.has("Role reviewer"));
    assert!(!file.exists());
    test.screen.click("Remove watcher");
    test.screen.click("Remove watcher for good");
    test.screen.shows("No role in agents/ yet.");
    test.wait(async move { runtime.shutdown().await });
}
