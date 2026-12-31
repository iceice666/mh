//! Editing the active local profile in a window without a display.

mod common;
#[path = "common/window.rs"]
mod window;

use std::fs;
use std::path::Path;

use mh_cli::{Launch, launch};
use mh_core::Runtime;
use mh_profile::Paths;
use ui_native_api::testing::Screen;
use window::Test;

fn open(test: &mut Test, dir: &Path) -> Runtime {
    let mut app = Launch::new(Paths::under(dir), "desktop".to_owned());
    app.paths.create().unwrap();
    app.window = Some(test.window.clone());
    let (runtime, plugins) = app.plugins(|_| true).unwrap();
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1200., 900.);
    test.screen.shows("Hide the left sidebar");
    test.screen.press("secondary-,");
    test.screen.click("Profile");
    test.screen.shows("desktop.toml");
    runtime
}

#[test]
fn general_and_toml_share_a_draft_until_save() {
    let dir = tempfile::tempdir().unwrap();
    let file = Paths::under(dir.path()).config.join("desktop.toml");
    let mut test = Test::new(Screen::new());
    let runtime = open(&mut test, dir.path());
    test.screen.shows("Built-in");
    assert!(!test.screen.can_click("Save"));
    test.screen.click("Small model");
    test.screen.write("invalid");
    test.screen.shows("Unsaved changes");
    test.screen.click("Save");
    test.screen.shows("small_model");
    assert!(!file.exists());
    test.screen.click("Small model");
    test.screen.press("secondary-a");
    test.screen.write("openai/gpt-4o-mini");
    test.screen.click("Profile TOML");
    test.screen.click("Profile General");
    test.screen.click("Close the settings");
    test.screen.press("secondary-,");
    test.screen.click("Profile");
    test.screen.click("Save");
    test.screen.shows("Local");
    assert!(!test.screen.can_click("Save"));
    let saved = fs::read_to_string(&file).unwrap();
    assert!(saved.contains("extends"));
    assert!(saved.contains("openai/gpt-4o-mini"));

    test.screen.click("Profile TOML");
    test.screen.click("Profile TOML source");
    test.screen.press("secondary-a");
    test.screen.write("[");
    test.screen.click("Profile General");
    test.screen.shows("desktop.toml:");
    test.screen.click("Save");
    assert_eq!(fs::read_to_string(&file).unwrap(), saved);
    test.screen.click("Discard");
    test.screen.click("Profile General");
    test.screen.shows("Small model");
    assert!(!test.screen.can_click("Save"));
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn a_managed_link_appearing_during_an_edit_locks_the_draft_until_discard() {
    let dir = tempfile::tempdir().unwrap();
    let file = Paths::under(dir.path()).config.join("desktop.toml");
    let mut test = Test::new(Screen::new());
    let runtime = open(&mut test, dir.path());
    test.screen.click("Small model");
    test.screen.write("openai/model");
    test.screen.shows("Unsaved changes");
    let target = dir.path().join("managed.toml");
    let managed = "[profile]\nextends = \"desktop\"\n";
    fs::write(&target, managed).unwrap();
    std::os::unix::fs::symlink(&target, &file).unwrap();
    test.screen.click("Save");
    test.screen.shows("Discard your draft");
    assert!(!test.screen.can_click("Save"));
    assert!(!test.screen.can_click("Enable llm-core"));
    test.screen.click("Discard");
    test.screen.shows("read-only");
    assert!(file.is_symlink());
    assert_eq!(fs::read_to_string(target).unwrap(), managed);
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn a_managed_profile_is_read_only_in_both_tabs() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::under(dir.path());
    paths.create().unwrap();
    let target = dir.path().join("managed.toml");
    let file = paths.config.join("desktop.toml");
    let text = "[profile]\nextends = \"desktop\"\n";
    fs::write(&target, text).unwrap();
    std::os::unix::fs::symlink(&target, &file).unwrap();
    let mut test = Test::new(Screen::new());
    let runtime = open(&mut test, dir.path());
    test.screen.shows("read-only");
    assert!(!test.screen.can_click("Save"));
    assert!(!test.screen.can_click("Enable llm-core"));
    test.screen.click("Profile TOML");
    test.screen.shows("Profile TOML source");
    assert!(!test.screen.can_click("Save"));
    assert!(file.is_symlink());
    assert_eq!(fs::read_to_string(target).unwrap(), text);
    test.wait(async move { runtime.shutdown().await });
}
