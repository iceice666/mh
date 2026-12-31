//! The files of the working directory in the window, in an app of gpui without a
//! display.

mod common;
#[path = "common/window.rs"]
mod window;

use std::net::SocketAddr;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use common::git::{git, git_env};
use common::remote::{Proxy, TOKEN, free_addr, rpc_server};
use common::{FakeLlm, Step, app, text};
use mh_cli::launch;
use mh_core::Runtime;
use mh_profile::Paths;
use ui_native_api::testing::Screen;
use window::{Plugins, Test, says};

/// What the view of the files says about itself.
const PANEL: &str = "Files of the working directory";
const NO_SESSION: &str = "This session does not exist yet";
/// How the text of a call begins that had no connection to the server: the second one
/// after the client has tried to connect again. The status bar has them too, after other
/// words.
const CUT: [&str; 2] = ["lost the connection to the server", "cannot connect to "];

/// Brings the view of the files to the screen. A narrow window hides the side, the
/// user can have closed it, and other views can be in front.
fn show_files(screen: &mut Screen) {
    screen.resize(1400.0, 900.0);
    screen.shows("the right sidebar");
    if screen.has("Show the right sidebar") {
        screen.click("Show the right sidebar");
    }
    screen.shows("Hide the right sidebar");
    if !screen.has(PANEL) {
        screen.click("Files");
    }
    screen.shows(PANEL);
}

/// A model that answers every message.
fn llm() -> FakeLlm {
    let llm = FakeLlm::default();
    llm.push((0..4).map(|_| Step::Reply(vec![text("Hello.")])));
    llm
}

/// The window of the desktop, which works in `dir`.
fn desktop(test: &mut Test, dir: &Path) -> Runtime {
    let (runtime, plugins) = test.plugins(dir, "desktop", &llm());
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    show_files(&mut test.screen);
    runtime
}

/// The first message makes the session.
fn send(test: &mut Test, message: &str) {
    test.screen.click("Message");
    test.screen.write(message);
    test.screen.press("enter");
    test.screen.shows(&format!("You: {message}"));
    test.screen.shows("Answer: Hello.");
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

/// Whether the window says that a call had no connection.
fn is_cut(screen: &mut Screen) -> bool {
    let is_it = |text: &String| CUT.iter().any(|start| text.starts_with(start));
    screen.text().iter().any(is_it)
}

/// How many texts of the window have `part` in them.
fn count(screen: &mut Screen, part: &str) -> usize {
    let texts = screen.text();
    texts.iter().filter(|text| text.contains(part)).count()
}

#[test]
fn the_tree_and_the_file_of_a_session() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path();
    std::fs::create_dir_all(work.join("docs/deep")).unwrap();
    std::fs::write(work.join("docs/guide.md"), "# The guide\n").unwrap();
    std::fs::write(work.join("notes.txt"), "first line\nsecond line\n").unwrap();
    std::fs::write(work.join("logo.bin"), [0, 159, 146, 150]).unwrap();
    std::fs::create_dir(work.join("many")).unwrap();
    for at in 0..=contract_workspace::MAX_ENTRIES {
        std::fs::write(work.join(format!("many/{at:04}")), "").unwrap();
    }
    let mut test = Test::new(Screen::new());
    let runtime = desktop(&mut test, work);

    // A session that does not exist has no files.
    test.screen.shows(NO_SESSION);
    assert!(!test.screen.has("notes.txt"));
    send(&mut test, "Hi");
    test.screen.shows("File notes.txt");
    assert!(!test.screen.has(NO_SESSION));
    for row in [
        "Directory docs, closed",
        "Directory mh, closed",
        "File logo.bin",
    ] {
        assert!(says(&mut test.screen, row), "{row}");
    }

    // A directory is listed when the user opens it.
    assert!(!test.screen.has("guide.md"));
    test.screen.click("Directory docs, closed");
    test.screen.shows("File docs/guide.md");
    assert!(says(&mut test.screen, "Directory docs, open"));
    test.screen.click("Directory docs/deep, closed");
    test.screen.shows("Empty directory");
    // What was open below a directory is open again with it.
    test.screen.click("Directory docs, open");
    test.screen
        .until("a closed directory", |screen| !screen.has("guide.md"));
    test.screen.click("Directory docs, closed");
    test.screen.shows("Directory docs/deep, open");
    test.screen.shows("Empty directory");
    test.screen.click("Directory docs, open");

    // A directory with too many entries says that some are missing.
    test.screen.click("Directory many, closed");
    test.screen.shows("File many/0000");
    assert!(test.screen.has("Only the first 2000 entries are shown"));
    test.screen.click("Directory many, open");

    test.screen.click("File notes.txt");
    test.screen.shows("Content of notes.txt");
    test.screen.shows("first line\nsecond line");
    test.screen.click("File logo.bin");
    test.screen.shows("This is a binary file of 4 bytes.");
    assert!(!test.screen.has("second line"));
    test.screen.click("Directory docs, closed");
    test.screen.click("File docs/guide.md");
    test.screen.shows("# The guide");

    // The content cannot be changed: not by a key that adds, not by one that removes.
    test.screen.click("Content of docs/guide.md");
    test.screen.write("typed");
    assert!(!test.screen.has("typed"));
    test.screen.press("backspace");
    assert!(says(&mut test.screen, "# The guide\n"));
    let on_disk = std::fs::read_to_string(work.join("docs/guide.md")).unwrap();
    assert_eq!(on_disk, "# The guide\n");

    // The path goes to the input of the conversation.
    let before = count(&mut test.screen, "docs/guide.md");
    test.screen.click("Add to conversation");
    test.screen.until("the path in the conversation", |screen| {
        count(screen, "docs/guide.md") > before
    });

    // Without the file, the tree has the whole height again.
    test.screen.click("Close docs/guide.md");
    test.screen
        .until("no content", |screen| !screen.has("# The guide"));
    assert!(says(&mut test.screen, "File docs/guide.md"));

    // A new session starts without files.
    test.screen.click("New session");
    test.screen.shows(NO_SESSION);
    assert!(!test.screen.has("File notes.txt"));
    test.wait(async move { runtime.shutdown().await });
    assert_eq!(test.screen.windows(), 0);
}

#[test]
fn what_git_leaves_out_is_marked() {
    let dir = tempfile::tempdir().unwrap();
    let settings = tempfile::tempdir().unwrap();
    let work = dir.path();
    git(work, &git_env(settings.path()), &["init", "--quiet"]);
    std::fs::write(work.join(".gitignore"), "build/\n*.log\n").unwrap();
    std::fs::create_dir(work.join("build")).unwrap();
    std::fs::write(work.join("build/out.o"), "o").unwrap();
    std::fs::write(work.join("run.log"), "ran").unwrap();
    std::fs::write(work.join("kept.txt"), "kept").unwrap();
    let mut test = Test::new(Screen::new());
    let runtime = desktop(&mut test, work);
    send(&mut test, "Hi");
    test.screen.shows("File kept.txt");
    for row in [
        "Directory build, closed, ignored",
        "File run.log, ignored",
        "File .gitignore",
        "File kept.txt",
    ] {
        assert!(says(&mut test.screen, row), "{row}");
    }
    // It can still be read.
    test.screen.click("File run.log, ignored");
    test.screen.shows("ran");
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn nothing_leads_out_of_the_working_directory() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let work = dir.path();
    std::fs::write(outside.path().join("secret.txt"), "top secret").unwrap();
    std::fs::write(work.join("inside.txt"), "plain text").unwrap();
    symlink(outside.path().join("secret.txt"), work.join("leak")).unwrap();
    symlink(outside.path(), work.join("way-out")).unwrap();
    let mut test = Test::new(Screen::new());
    let runtime = desktop(&mut test, work);
    send(&mut test, "Hi");
    test.screen.shows("File inside.txt");

    // No row goes up from the working directory.
    let rows = test.screen.text();
    let is_row = |text: &&String| {
        ["Directory ", "File ", "Link "]
            .iter()
            .any(|kind| text.starts_with(kind))
    };
    let rows: Vec<&String> = rows.iter().filter(is_row).collect();
    assert!(rows.len() >= 4, "{rows:?}");
    assert!(rows.iter().all(|row| !row.contains("..")), "{rows:?}");

    // A link that leaves it is refused, and the window says so.
    for link in ["leak", "way-out"] {
        test.screen.click(&format!("Link {link}"));
        test.screen.shows(&format!("Selected file {link}"));
        test.screen
            .shows("the path is outside the working directory");
        assert!(!test.screen.has("top secret"));
        assert!(!test.screen.has("secret.txt"));
    }
    // So are the directories of the program.
    test.screen.click("Directory mh, closed");
    test.screen.click("Directory mh/data, closed");
    test.screen.shows("Directory mh/data, open");
    test.screen.shows("the path is in a directory of mh itself");
    for inside in ["Directory mh/data/", "File mh/data/"] {
        assert!(!test.screen.has(inside), "{inside}");
    }

    // The rest still works.
    test.screen.click("File inside.txt");
    test.screen.shows("plain text");
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn a_change_on_the_disk_shows_by_itself() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path();
    std::fs::create_dir(work.join("docs")).unwrap();
    std::fs::write(work.join("docs/guide.md"), "# The guide\n").unwrap();
    std::fs::write(work.join("notes.txt"), "notes").unwrap();
    let mut test = Test::new(Screen::new());
    let runtime = desktop(&mut test, work);
    send(&mut test, "Hi");
    test.screen.click("Directory docs, closed");
    test.screen.click("File docs/guide.md");
    test.screen.shows("# The guide");

    // Nobody clicks from here on.
    std::fs::write(work.join("later.txt"), "new").unwrap();
    test.screen.shows("File later.txt");
    // The tree is open as it was, and the file is still selected.
    assert!(says(&mut test.screen, "Directory docs, open"));
    assert!(test.screen.has("Content of docs/guide.md"));
    std::fs::write(work.join("docs/more.md"), "more").unwrap();
    test.screen.shows("File docs/more.md");
    std::fs::write(work.join("docs/guide.md"), "# Another text\n").unwrap();
    test.screen.shows("# Another text");
    assert!(!test.screen.has("# The guide"));

    // What is gone leaves the screen.
    std::fs::remove_file(work.join("docs/guide.md")).unwrap();
    test.screen
        .until("no file", |screen| !screen.has("docs/guide.md"));
    assert!(!test.screen.has("# Another text"));
    assert!(says(&mut test.screen, "File docs/more.md"));
    std::fs::remove_dir_all(work.join("docs")).unwrap();
    test.screen
        .until("no directory", |screen| !screen.has("Directory docs"));
    assert!(says(&mut test.screen, "File later.txt"));
    test.wait(async move { runtime.shutdown().await });
}

/// The server exports the agent, and not its files.
#[test]
fn a_server_that_does_not_offer_its_files() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let mut test = Test::new(Screen::new());
    let addr = free_addr();
    let mut server = rpc_server(dir, addr, "agent.service\", \"ui.feed");
    server.push(Arc::new(contrib_core::ContribCore));
    server.push(Arc::new(approval_default::ApprovalDefault));
    let of = dir.to_path_buf();
    let app = test.wait(async move { app(&of, llm(), server).await });
    std::fs::write(dir.join("work/there.txt"), "there").unwrap();
    let (runtime, plugins) = remote(&test, dir, addr);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    show_files(&mut test.screen);
    test.screen.shows("Connected");
    test.screen.shows(NO_SESSION);

    send(&mut test, "Hi");
    test.screen
        .shows("The server does not offer its files to clients.");
    assert!(test.screen.has("add `workspace.service` to `export`"));
    for nothing in ["there.txt", "Try again", "Loading the files"] {
        assert!(!test.screen.has(nothing), "{nothing}");
    }
    // The conversation goes on.
    test.screen.click("Message");
    test.screen.write("Once more");
    test.screen.press("enter");
    test.screen.shows("You: Once more");
    test.screen.until("the second answer", |screen| {
        count(screen, "Answer: Hello.") == 2
    });
    assert!(test.screen.has("The server does not offer its files"));
    test.wait(async move { runtime.shutdown().await });
    test.wait(async move { app.stop().await });
}

/// The server exports its files too, and the connection goes away for a while.
#[test]
fn the_files_of_a_server() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let mut test = Test::new(Screen::new());
    let addr = free_addr();
    let paths = Paths::under(&dir.join("mh"));
    let own: Vec<PathBuf> = paths.all().map(|dir| dir.to_path_buf()).into();
    let worktrees = mh_cli::worktrees(&paths);
    let workspace = workspace_git::WorkspaceGit::new(paths.data.clone(), worktrees, own);
    let export = "agent.service\", \"ui.feed\", \"workspace.service";
    let mut server = rpc_server(dir, addr, export);
    server.push(Arc::new(contrib_core::ContribCore));
    server.push(Arc::new(approval_default::ApprovalDefault));
    server.push(Arc::new(workspace));
    let of = dir.to_path_buf();
    let app = test.wait(async move { app(&of, llm(), server).await });
    let work = dir.join("work");
    std::fs::create_dir(work.join("docs")).unwrap();
    std::fs::write(work.join("docs/guide.md"), "# The guide\n").unwrap();
    std::fs::write(work.join("there.txt"), "over there").unwrap();
    let proxy = test.wait(async move { Proxy::start(addr).await });
    let (runtime, plugins) = remote(&test, dir, proxy.addr);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    show_files(&mut test.screen);
    test.screen.shows("Connected");
    send(&mut test, "Hi");

    test.screen.shows("File there.txt");
    test.screen.click("File there.txt");
    test.screen.shows("over there");
    std::fs::write(work.join("later.txt"), "new").unwrap();
    test.screen.shows("File later.txt");

    // Without the connection, the tree stays, and what is asked for fails with a text.
    proxy.cut();
    test.screen.shows("Reconnecting");
    assert!(says(&mut test.screen, "File there.txt"));
    test.screen.click("Directory docs, closed");
    test.screen.shows("Directory docs, open");
    test.screen.until("the failed call", is_cut);
    assert!(!test.screen.has("guide.md"));
    // A session that comes to the screen now has no tree, and a way to ask again.
    test.screen.click("New session");
    test.screen.shows(NO_SESSION);
    test.screen.click("Hi");
    test.screen.shows("Try again");
    assert!(is_cut(&mut test.screen));
    assert!(!test.screen.has("File there.txt"));
    test.screen.click("Try again");

    // With the connection, the files come back by themselves.
    proxy.restore();
    test.screen.shows("Connected");
    test.screen.shows("File there.txt");
    test.screen
        .until("no error", |screen| !screen.has("Try again"));
    assert!(!is_cut(&mut test.screen));
    test.screen.click("Directory docs, closed");
    test.screen.shows("File docs/guide.md");
    test.wait(async move { runtime.shutdown().await });
    test.wait(async move { app.stop().await });
}

#[test]
fn a_new_session_has_no_files() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("notes.txt"), "notes").unwrap();
    let mut test = Test::new(Screen::new());
    let runtime = desktop(&mut test, dir.path());
    test.screen.shows(NO_SESSION);
    assert!(test.screen.has("after the first message"));
    for nothing in ["notes.txt", "Loading the files", "Add to conversation"] {
        assert!(!test.screen.has(nothing), "{nothing}");
    }
    // The session of the first message has them, and a new one has none again.
    send(&mut test, "Hi");
    test.screen.shows("File notes.txt");
    assert!(!test.screen.has(NO_SESSION));
    test.screen.click("New session");
    test.screen.shows(NO_SESSION);
    assert!(!test.screen.has("notes.txt"));
    test.screen.click("Hi");
    test.screen.shows("File notes.txt");
    test.wait(async move { runtime.shutdown().await });
}
