//! A window that goes from one server to another one, and back.

mod common;
#[path = "common/window.rs"]
mod window;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use common::remote::{TOKEN, free_addr, rpc_server};
use common::{App, FakeLlm, Step, app, text};
use contract_agent::SessionState;
use mh_cli::launch;
use mh_profile::Paths;
use tokio::sync::mpsc;
use ui_native_api::testing::Screen;
use window::{Test, remote, row, says};

/// A server in `dir/name`, with a model that follows a script.
fn server(test: &mut Test, dir: &Path, name: &str, llm: &FakeLlm) -> (App, SocketAddr) {
    let addr = free_addr();
    let home = dir.join(name);
    std::fs::create_dir_all(&home).unwrap();
    let mut plugins = rpc_server(&home, addr, "agent.service\", \"ui.feed");
    plugins.push(Arc::new(contrib_core::ContribCore));
    let llm = llm.clone();
    let app = test.wait(async move { app(&home, llm, plugins).await });
    (app, addr)
}

fn count(screen: &mut Screen, part: &str) -> usize {
    let all = screen.text();
    all.iter().filter(|said| said.contains(part)).count()
}

#[test]
fn a_window_that_switches_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let mut test = Test::new(Screen::new());
    let (slow, parts) = mpsc::unbounded_channel();
    let llm = FakeLlm::default();
    llm.push([Step::Slow(parts)]);
    let (here, home) = server(&mut test, dir, "here", &llm);
    let llm = FakeLlm::default();
    llm.push([Step::Reply(vec![text("From far.")])]);
    let (there, far) = server(&mut test, dir, "there", &llm);

    let (runtime, plugins) = remote(&test, dir, home);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.shows("Connected");
    test.screen.shows("Server default, switch");
    // A turn runs on the first server, and the user has begun the next message.
    test.screen.write("First");
    test.screen.press("enter");
    test.screen.shows("You: First");
    slow.send("a ".to_string()).unwrap();
    test.screen.shows("Answer: a ");
    test.screen.write("kept for here");
    test.screen
        .until("the draft", |screen| says(screen, "kept for here"));

    // The user tells the window about a second server.
    test.screen.click("Settings");
    test.screen.click("Connections");
    test.screen.shows("Server default, in use");
    test.screen.click("Name of the server");
    test.screen.write("office");
    test.screen.click("Address of the server");
    test.screen.write(&format!("ws://{far}"));
    test.screen.click("File with the token");
    test.screen.write("office.token");
    test.screen.click("Add server");
    test.screen.shows("Server office");
    // Without the token there is no switch, and the server of before stays.
    test.screen.click("Switch to office");
    test.screen.shows("cannot read the token file");
    assert!(test.screen.has("Server default, in use"));
    let config = Paths::under(&dir.join("client/mh")).config;
    std::fs::write(config.join("office.token"), TOKEN).unwrap();
    test.screen.click("Switch to office");
    test.screen.shows("Server office, in use");
    test.screen.press("escape");

    // The window shows the other server: its list, no session, and an empty input.
    test.screen.shows("Connected to office");
    test.screen.shows("Server office, switch");
    test.screen
        .until("the other list", |screen| !screen.has("First"));
    assert!(!test.screen.has("kept for here"));
    test.screen.write("Second");
    test.screen.press("enter");
    test.screen.shows("Answer: From far.");
    row(&mut test.screen, "Second");

    // The turn on the first server went on meanwhile.
    slow.send("b".to_string()).unwrap();
    drop(slow);
    let agent = here.agent.clone();
    test.wait(async move {
        loop {
            let page = agent.list_sessions(None, 10).await.unwrap();
            if page.sessions[0].state == SessionState::Idle {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });

    // Back on the first server: its list, and the conversation is whole and there one
    // time.
    test.screen.click("Server office, switch");
    test.screen.click("default");
    test.screen.shows("Server default, switch");
    test.screen
        .until("the first list", |screen| !screen.has("Second"));
    let first = row(&mut test.screen, "First");
    test.screen.click(&first);
    test.screen.shows("Answer: a b");
    assert_eq!(count(&mut test.screen, "You: First"), 1);
    assert_eq!(count(&mut test.screen, "Answer: a"), 1);
    assert!(!test.screen.has("From far."));
    // The message that the user had begun there is in the input again.
    test.screen.until("the draft of before", |screen| {
        says(screen, "kept for here")
    });

    // The next start knows the second server, and begins with the one of the profile.
    test.wait(async move { runtime.shutdown().await });
    let (runtime, plugins) = remote(&test, dir, home);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.shows("Server default, switch");
    test.screen.click("Server default, switch");
    test.screen.shows("office");
    test.screen.press("escape");
    // The start of a new session says which machine it is for, and can go to another.
    test.screen.click("New session");
    test.screen.click("Choose the machine");
    test.screen.click("office");
    test.screen.shows("Server office, switch");
    test.screen
        .until("the machine", |screen| says(screen, "office"));
    test.wait(async move { runtime.shutdown().await });
    test.wait(async move {
        here.stop().await;
        there.stop().await;
    });
}

/// The window of this machine with a server that somebody started on another one, for
/// example a Linux machine for a window on macOS. It runs only when asked:
///
/// ```sh
/// MH_TEST_SERVER=ws://127.0.0.1:17400 MH_TEST_TOKEN=... \
///     cargo test -p mh-cli --test gui_servers -- --ignored
/// ```
///
/// The server exports all its Services, and its directory is a repository with `a.txt`
/// (`alpha`, `beta`, `gamma`) in its one commit. Its profile names a model, so that it
/// takes a message. Nobody has to answer for that model.
#[test]
#[ignore = "needs a server on another machine"]
fn a_window_for_a_server_on_another_machine() {
    let url = std::env::var("MH_TEST_SERVER").expect("MH_TEST_SERVER names the server");
    let token = std::env::var("MH_TEST_TOKEN").expect("MH_TEST_TOKEN has its token");
    let addr: SocketAddr = url.trim_start_matches("ws://").parse().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let mut test = Test::new(Screen::new());
    let (runtime, plugins) = remote(&test, dir, addr);
    let config = Paths::under(&dir.join("client/mh")).config;
    std::fs::write(config.join("token"), token).unwrap();
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.resize(1400.0, 900.0);
    test.screen.shows("Connected");
    // A message makes the session. The turn can fail: the files do not need it.
    test.screen.write("Hello from another system");
    test.screen.press("enter");
    test.screen.shows("You: Hello from another system");
    test.screen.shows("Branch main");

    // The files of the server.
    test.screen.click("Show Files");
    test.screen.click("File a.txt");
    test.screen.shows("gamma");
    // A shell there says what kind of system it is, and changes the file.
    test.screen.click("Show the bottom panel");
    test.screen.click("New terminal");
    test.screen.shows("Terminal 1");
    test.screen.write("uname -s; echo more >> a.txt");
    test.screen.press("enter");
    test.screen.until("the kind of the system", |screen| {
        screen.has("\nLinux") || screen.has("\nDarwin")
    });
    let kind = match test.screen.has("\nLinux") {
        true => "Linux",
        false => "Darwin",
    };
    println!("the server runs on {kind}");
    // The review has the change, and takes it back.
    test.screen.click("Review");
    test.screen.shows("Changed a.txt, +1 -0");
    test.screen.click("Changed a.txt, +1 -0");
    test.screen
        .until("the new line", |screen| says(screen, "more"));
    test.screen.click("Revert a.txt");
    test.screen.click("Revert");
    test.screen.shows("No changes.");
    test.wait(async move { runtime.shutdown().await });
}
