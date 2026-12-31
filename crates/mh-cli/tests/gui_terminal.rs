//! The terminals in the window, in an app of gpui without a display. The shells are
//! real ones, in real pseudo terminals.

mod common;
#[path = "common/window.rs"]
mod window;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::remote::{Proxy, TOKEN, free_addr, rpc_server};
use common::{FakeLlm, Step, app, text};
use mh_cli::launch;
use mh_core::{Plugin, PluginState, Runtime};
use mh_profile::Paths;
use ui_native_api::testing::Screen;
use window::{Plugins, Test, active, says};

/// The plugin with the terminals, with a shell that has nothing of the person who runs
/// the test: no settings, and a prompt that is known.
fn shells(home: &Path) -> Arc<dyn Plugin> {
    let env = [("HOME", home.to_str().unwrap()), ("PS1", "$ "), ("ENV", "")];
    let env = env.map(|(name, value)| (name.to_string(), value.to_string()));
    let plugin = terminal_pty::TerminalPty::default()
        .with_shell("/bin/sh".into())
        .with_env(env.into());
    Arc::new(plugin)
}

/// The profile `desktop`, with the shell of the tests in place of the login shell.
fn desktop(test: &Test, dir: &Path, llm: &FakeLlm) -> (Runtime, Plugins) {
    let (runtime, mut plugins) = test.plugins(dir, "desktop", llm);
    plugins.retain(|plugin| plugin.manifest().name != "terminal-pty");
    plugins.push(shells(dir));
    (runtime, plugins)
}

/// The client of the profile `remote`, connected to `addr`.
fn remote(test: &Test, dir: &Path, addr: SocketAddr) -> (Runtime, Plugins) {
    let paths = Paths::under(&dir.join("client/mh"));
    std::fs::create_dir_all(&paths.config).unwrap();
    std::fs::write(paths.config.join("token"), format!("{TOKEN}\n")).unwrap();
    let text =
        format!("[profile]\nextends = \"remote\"\n[plugin.rpc-client]\nurl = \"ws://{addr}\"\n");
    std::fs::write(paths.config.join("remote.toml"), text).unwrap();
    let (runtime, mut plugins) = test.plugins(&dir.join("client"), "remote", &FakeLlm::default());
    // The model is on the server.
    plugins.pop();
    (runtime, plugins)
}

/// Makes the window large enough for all its parts, and opens the panel. The start of a
/// new session has no switch for it, but the shortcut works there too.
fn open_panel(screen: &mut Screen) {
    screen.resize(1200.0, 800.0);
    assert!(!screen.has("the bottom panel"));
    screen.press("secondary-j");
    screen.shows("Hide the bottom panel");
}

/// What the terminal in front shows. Its lines start with the prompt of the shell.
fn terminal(screen: &mut Screen) -> String {
    let mut texts = screen.text().into_iter();
    let found = texts.find(|text| text.starts_with('$') || text.contains("\n$"));
    found.unwrap_or_default()
}

/// Waits until the terminal in front shows this.
fn shows(screen: &mut Screen, part: &str) {
    screen.until(part, |screen| terminal(screen).contains(part));
}

/// Waits for a terminal that shows a prompt and nothing else.
fn is_new(screen: &mut Screen) {
    screen.until("a new terminal", |screen| terminal(screen) == "$");
}

/// Types a command and presses Enter.
fn run(screen: &mut Screen, command: &str) {
    screen.write(command);
    screen.press("enter");
}

/// Asks the shell for the lines and the columns of its terminal. Each question has a
/// name of its own, so that an old answer is not read again.
fn size(screen: &mut Screen, name: &str) -> (u32, u32) {
    run(screen, &format!("echo {name}=$(stty size)="));
    let mut found = None;
    screen.until("the size of the terminal", |screen| {
        let shown = terminal(screen);
        // The line with the answer: the line with the command starts with the prompt.
        let answer = shown.lines().find_map(|line| {
            let sizes = line
                .strip_prefix(name)?
                .strip_prefix('=')?
                .strip_suffix('=')?;
            let (lines, columns) = sizes.split_once(' ')?;
            Some((lines.parse().ok()?, columns.parse().ok()?))
        });
        found = answer;
        found.is_some()
    });
    found.expect("it was there")
}

#[test]
fn a_shell_on_the_desktop() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let (runtime, plugins) = desktop(&test, dir.path(), &FakeLlm::default());
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    open_panel(&mut test.screen);
    test.screen.shows("No terminal is open.");

    test.screen.click("New terminal");
    is_new(&mut test.screen);
    assert!(says(&mut test.screen, "Terminal 1"));
    run(&mut test.screen, "echo $((40+2))");
    shows(&mut test.screen, "$ echo $((40+2))\n42\n$");
    // No session is on the screen: the shell is where a new one would work.
    run(&mut test.screen, "basename \"$PWD\"");
    let name = dir.path().file_name().unwrap().to_str().unwrap();
    shows(&mut test.screen, &format!("\n{name}\n$"));

    // Tab and Control-C are keys for the shell, and not for the window.
    run(&mut test.screen, "cat -vt");
    test.screen.press("tab");
    test.screen.write("x");
    test.screen.press("enter");
    shows(&mut test.screen, "\n^Ix");
    test.screen.press("ctrl-c");
    shows(&mut test.screen, "^C\n$");

    // A program that takes the whole screen, on the other screen of the terminal.
    let lines = terminal(&mut test.screen);
    run(
        &mut test.screen,
        "printf '\\033[?1049h\\033[2J\\033[3;5HFULL-SCREEN'; cat",
    );
    test.screen
        .until("the program", |screen| says(screen, "\n\n    FULL-SCREEN"));
    // It ends, and the lines of before are back.
    test.screen.press("ctrl-d");
    test.screen
        .until("end of the program", |s| s.has("FULL-SCREEN$"));
    run(&mut test.screen, "printf '\\033[?1049l'");
    shows(&mut test.screen, &lines);
    shows(&mut test.screen, "FULL-SCREEN'; cat\n$");

    // A window of another size is a terminal of another size.
    let before = size(&mut test.screen, "first");
    test.screen.resize(900.0, 800.0);
    let start = Instant::now();
    let mut asked = 0;
    let after = loop {
        asked += 1;
        let now = size(&mut test.screen, &format!("again{asked}"));
        if now != before {
            break now;
        }
        let waited = start.elapsed();
        assert!(waited < Duration::from_secs(20), "still {before:?}");
    };
    assert!(after.1 < before.1, "{before:?} and then {after:?}");
    assert_eq!(after.0, before.0);

    // The shell ends. The tab stays, and says how.
    run(&mut test.screen, "exit 3");
    test.screen.shows("Terminal 1: Exited with status 3");
    assert!(says(&mut test.screen, "Terminal 1"));
    assert!(terminal(&mut test.screen).contains("$ exit 3"));

    // Each terminal has a tab and a screen of its own.
    test.screen.click("New terminal");
    test.screen
        .until("the tab", |screen| says(screen, "Terminal 2"));
    is_new(&mut test.screen);
    assert!(!test.screen.has("Exited with status"));
    run(&mut test.screen, "echo second-$((1+1))");
    shows(&mut test.screen, "\nsecond-2\n$");
    test.screen.click("Terminal 1");
    test.screen.shows("Terminal 1: Exited with status 3");
    shows(&mut test.screen, "$ exit 3");
    assert!(!terminal(&mut test.screen).contains("second-2"));
    test.screen.click("Terminal 2");
    shows(&mut test.screen, "\nsecond-2\n$");
    assert!(!test.screen.has("Exited with status"));

    // A closed tab is gone, and the other one is in front.
    test.screen.click("Close Terminal 1");
    test.screen
        .until("end of the tab", |screen| !says(screen, "Terminal 1"));
    assert!(says(&mut test.screen, "Terminal 2"));
    shows(&mut test.screen, "\nsecond-2\n$");
    run(&mut test.screen, "echo still-$((2+2))");
    shows(&mut test.screen, "\nstill-4\n$");
    test.screen.click("Close Terminal 2");
    test.screen.shows("No terminal is open.");
    assert!(!says(&mut test.screen, "Terminal 2"));
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn a_terminal_that_runs_already_gets_a_tab() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let (runtime, plugins) = desktop(&test, dir.path(), &FakeLlm::default());
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    open_panel(&mut test.screen);
    test.screen.click("New terminal");
    is_new(&mut test.screen);
    run(&mut test.screen, "MARK=kept; echo started-$((20+3))");
    shows(&mut test.screen, "\nstarted-23\n$");

    // The view goes away. The shell belongs to the agent, and lives on.
    let of = runtime.clone();
    test.wait(async move { of.disable("ui-terminal").await })
        .unwrap();
    test.screen
        .until("end of the view", |screen| !screen.has("New terminal"));
    assert_eq!(active(&runtime, "ui-terminal"), PluginState::Disabled);
    assert!(!says(&mut test.screen, "Terminal 1"));

    // A new view finds it, with what it printed.
    let of = runtime.clone();
    test.wait(async move { of.enable("ui-terminal").await })
        .unwrap();
    test.screen.shows("New terminal");
    test.screen
        .until("the tab", |screen| says(screen, "Terminal 1"));
    shows(&mut test.screen, "\nstarted-23\n$");
    // The same shell: it still has its variable.
    test.screen.click("Terminal 1");
    run(&mut test.screen, "echo $MARK-$((2+2))");
    shows(&mut test.screen, "\nkept-4\n$");
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn the_selected_text_goes_to_the_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let (runtime, plugins) = desktop(&test, dir.path(), &FakeLlm::default());
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    open_panel(&mut test.screen);
    test.screen.click("New terminal");
    is_new(&mut test.screen);
    assert!(!test.screen.has("Add to conversation"));
    // The same letter everywhere: whatever the mouse selects in a line is known.
    run(&mut test.screen, "printf 'X%.0s' $(seq 1 6000); echo");
    shows(&mut test.screen, "XXXXXXXX\n$");
    // The panel is the lowest part of the window, below the conversation.
    test.screen.drag((300.0, 640.0), (500.0, 640.0));
    test.screen.click("Add to conversation");
    let is_selection = |text: &String| text.len() > 3 && text.chars().all(|c| c == 'X');
    test.screen.until("the text in the input", |screen| {
        screen.text().iter().any(is_selection)
    });
    // The selection is used up.
    assert!(!test.screen.has("Add to conversation"));
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn a_program_that_asks_for_the_mouse() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let (runtime, plugins) = desktop(&test, dir.path(), &FakeLlm::default());
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    open_panel(&mut test.screen);
    test.screen.click("New terminal");
    is_new(&mut test.screen);
    // The program wants the clicks, in the SGR form. The terminal shows what it gets.
    run(
        &mut test.screen,
        "printf '\\033[?1000h\\033[?1006h'; echo ready; cat -v",
    );
    shows(&mut test.screen, "\nready");
    // The button goes down in one cell and up in another one of the same line.
    test.screen.drag((300.0, 640.0), (500.0, 640.0));
    let mut reports = Vec::new();
    test.screen.until("the reports of the mouse", |screen| {
        let shown = terminal(screen);
        let cells = shown.split("^[[<0;").skip(1).map(|report| {
            let end = report.find(['M', 'm'])?;
            let (column, line) = report[..end].split_once(';')?;
            let cell: (u32, u32) = (column.parse().ok()?, line.parse().ok()?);
            Some((cell, &report[end..=end] == "M"))
        });
        reports = cells.flatten().collect();
        reports.len() == 2
    });
    let [(down, is_down), (up, is_up)] = reports[..] else {
        unreachable!("there are two");
    };
    assert!(is_down && !is_up, "{reports:?}");
    assert!(down.0 > 1 && down.0 < up.0, "{reports:?}");
    assert!(down.1 > 1 && down.1 == up.1, "{reports:?}");
    // The mouse belongs to the program: nothing is selected.
    assert!(!test.screen.has("Add to conversation"));
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn a_shell_of_a_server() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let mut test = Test::new(Screen::new());
    let addr = free_addr();
    let export = "agent.service\", \"ui.feed\", \"terminal.service";
    let mut server = rpc_server(dir, addr, export);
    server.push(Arc::new(contrib_core::ContribCore));
    server.push(shells(dir));
    let of = dir.to_path_buf();
    let app = test.wait(async move { app(&of, FakeLlm::default(), server).await });
    let proxy = test.wait(async move { Proxy::start(addr).await });
    let (runtime, plugins) = remote(&test, dir, proxy.addr);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.shows("Connected");
    open_panel(&mut test.screen);
    test.screen.shows("No terminal is open.");

    // The keys go through the connection, and the output comes back.
    test.screen.click("New terminal");
    is_new(&mut test.screen);
    run(&mut test.screen, "MARK=kept; echo $((40+2))");
    shows(&mut test.screen, "\n42\n$");
    // The shell runs on the server, where a new session would work.
    run(&mut test.screen, "basename \"$PWD\"");
    shows(&mut test.screen, "\nwork\n$");

    // The connection breaks. What is typed now is lost, and the tab says so.
    proxy.cut();
    test.screen.shows("Reconnecting");
    run(&mut test.screen, "echo lost-$((3+3))");
    test.screen.shows("Terminal 1: What you typed was not sent");
    proxy.restore();
    test.screen.shows("Connected");
    // The screen goes on with what the shell has shown, and the shell is the same one.
    run(&mut test.screen, "echo $MARK-$((5+5))");
    shows(&mut test.screen, "\nkept-10\n$");
    let shown = terminal(&mut test.screen);
    assert!(shown.contains("\n42\n$"), "{shown}");
    // Nothing was sent a second time.
    assert!(!shown.contains("lost-6"), "{shown}");
    assert!(!test.screen.has("was not sent"));
    assert!(says(&mut test.screen, "Terminal 1"));
    assert!(!says(&mut test.screen, "Terminal 2"));

    test.wait(async move { runtime.shutdown().await });
    test.wait(app.stop());
}

#[test]
fn a_server_that_keeps_its_shell() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let mut test = Test::new(Screen::new());
    let addr = free_addr();
    let llm = FakeLlm::default();
    llm.push([Step::Reply(vec![text("Hello.")])]);
    // The server has terminals, but does not give them to its clients.
    let mut server = rpc_server(dir, addr, "agent.service\", \"ui.feed");
    server.push(Arc::new(contrib_core::ContribCore));
    server.push(shells(dir));
    let (of, for_app) = (dir.to_path_buf(), llm.clone());
    let app = test.wait(async move { app(&of, for_app, server).await });
    let (runtime, plugins) = remote(&test, dir, addr);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.shows("Connected");
    open_panel(&mut test.screen);
    test.screen
        .shows("The server does not give a shell to its clients.");
    test.screen.shows("add `terminal.service` to `export`");
    assert!(!test.screen.has("New terminal"));
    assert_eq!(active(&runtime, "ui-terminal"), PluginState::Active);

    // The rest of the window works.
    test.screen.write("Hi");
    test.screen.press("enter");
    test.screen.shows("Answer: Hello.");
    assert!(test.screen.has("does not give a shell"));
    test.wait(async move { runtime.shutdown().await });
    test.wait(app.stop());
}
