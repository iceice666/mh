//! The panel with the changes of a session, with the real git.

mod common;
#[path = "common/window.rs"]
mod window;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use common::git::{git, git_env, repo};
use common::remote::{free_addr, rpc_server};
use common::{FakeLlm, Step, app, call, text};
use mh_cli::launch;
use mh_core::Runtime;
use mh_profile::Paths;
use serde_json::json;
use ui_native_api::testing::Screen;
use window::{Plugins, Test, remote, says};

type Env = Vec<(String, String)>;

/// The window with the agent in the same process. git has the settings of nobody.
fn desktop(test: &Test, work: &Path, llm: &FakeLlm, env: &Env) -> (Runtime, Plugins) {
    let (runtime, mut plugins) = test.plugins(work, "desktop", llm);
    plugins.retain(|plugin| plugin.manifest().name != "workspace-git");
    let paths = Paths::under(&work.join("mh"));
    let own: Vec<PathBuf> = paths.all().map(|dir| dir.to_path_buf()).into();
    let files =
        workspace_git::WorkspaceGit::new(paths.data.clone(), mh_cli::worktrees(&paths), own);
    plugins.push(Arc::new(files.with_git_env(env.clone())));
    (runtime, plugins)
}

fn shell(id: &str, command: &str) -> contract_llm::Block {
    call(id, "shell", json!({"command": command}))
}

const A: &str = "alpha\nbeta\ngamma\n";

/// A repository in `root/work`, on a branch with one commit of its own.
fn branch(root: &Path) -> (PathBuf, Env) {
    let env = git_env(root);
    let work = root.join("work");
    let files = [
        ("a.txt", A),
        ("src/lib.rs", "// code\n"),
        // The directories of the program are in the working directory here.
        ("src/list.rs", "// a list\n"),
        (".gitignore", "mh/\n*.o\n"),
    ];
    repo(&work, &env, &files);
    git(
        root,
        &env,
        &["clone", "--quiet", "--bare", "work", "origin.git"],
    );
    let origin = root.join("origin.git");
    git(
        &work,
        &env,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&work, &env, &["fetch", "--quiet", "origin"]);
    git(&work, &env, &["remote", "set-head", "origin", "main"]);
    git(&work, &env, &["switch", "--quiet", "-c", "feature"]);
    std::fs::write(work.join("src/lib.rs"), "// better code\n").unwrap();
    let commit = ["commit", "--quiet", "--all", "--message", "on the branch"];
    git(&work, &env, &commit);
    (work, env)
}

fn until_file(screen: &mut Screen, file: &Path, content: &str) {
    let is_so = |_: &mut Screen| std::fs::read_to_string(file).ok().as_deref() == Some(content);
    screen.until(&format!("{} as expected", file.display()), is_so);
}

#[test]
fn the_changes_of_a_turn_are_reviewed() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let (work, env) = branch(&root);
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    let change = "printf 'alpha\\nBETA-CHANGED\\ngamma\\n' > a.txt; echo fresh > new.txt";
    llm.push([
        Step::Reply(vec![shell("c1", change)]),
        Step::Reply(vec![text("Done.")]),
        Step::Reply(vec![text("I see.")]),
    ]);
    let (runtime, plugins) = desktop(&test, &work, &llm, &env);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.shows("New session");
    test.screen.write("Change it");
    test.screen.press("enter");
    test.screen.click("Approve");
    test.screen.shows("Answer: Done.");
    // The title bar says where the session works.
    test.screen.shows("Branch feature");

    // What is not committed: the same files and counts as git says.
    test.screen.click("Review");
    test.screen.shows("Changed a.txt, +1 -1");
    test.screen.shows("Added new.txt, +1 -0");
    assert_eq!(git(&work, &env, &["diff", "--numstat"]), "1\t1\ta.txt");
    assert!(!test.screen.has("src/lib.rs"));
    test.screen.click("Changed a.txt, +1 -1");
    // The lines, each one by itself. The removed one is there too.
    test.screen
        .until("the lines", |screen| says(screen, "BETA-CHANGED"));
    assert!(says(&mut test.screen, "beta") && says(&mut test.screen, "gamma"));

    // The last turn: a command made these changes, and they are there.
    test.screen.click("Last turn");
    test.screen
        .until("the other scope", |screen| !says(screen, "BETA-CHANGED"));
    test.screen.shows("Changed a.txt, +1 -1");
    test.screen.shows("Added new.txt, +1 -0");
    // The branch: its commit too.
    test.screen.click("Branch");
    test.screen.shows("Changed src/lib.rs, +1 -1");
    assert!(test.screen.has("Changed a.txt, +1 -1"));
    test.screen.click("Uncommitted");
    test.screen
        .until("the first scope", |screen| !screen.has("src/lib.rs"));

    // The user says something about a line. It goes to the model with the next
    // message: the file, the line and the words.
    test.screen.click("Changed a.txt, +1 -1");
    // The button for it shows at the end of the lines that are chosen.
    test.screen.click("Select Modified line 2");
    test.screen.click("Add annotation to line 2");
    test.screen.shows("Comment on line 2 of a.txt");
    test.screen.write("Use small letters");
    test.screen.press("enter");
    test.screen
        .shows("The comment goes with your next message.");
    test.screen.until("the comment in the input", |screen| {
        says(screen, "a.txt:2-2: Use small letters")
    });
    test.screen.click("Message");
    test.screen.press("enter");
    test.screen.shows("Answer: I see.");
    let request = format!("{:?}", llm.last_request().messages);
    assert!(
        request.contains("a.txt:2-2: Use small letters"),
        "{request}"
    );

    // One part goes back, and the file is as it was.
    test.screen.click("Take back the change at line 1");
    test.screen
        .shows("Take back the change at line 1 of a.txt?");
    assert_eq!(
        std::fs::read_to_string(work.join("a.txt"))
            .unwrap()
            .lines()
            .nth(1),
        Some("BETA-CHANGED")
    );
    test.screen.click("Take back");
    until_file(&mut test.screen, &work.join("a.txt"), A);
    test.screen
        .until("a shorter list", |screen| !screen.has("Changed a.txt"));

    // Another change comes from outside, and the list has it without a click.
    std::fs::write(work.join("src/lib.rs"), "// worse code\n").unwrap();
    test.screen.shows("Changed src/lib.rs, +1 -1");
    // A commit has only the files that the user chose.
    test.screen.click("Leave src/lib.rs out of the commit");
    test.screen.shows("Put src/lib.rs into the commit");
    test.screen.click("Commit message");
    test.screen.write("add a file");
    test.screen.click("Commit 1 file");
    test.screen.shows("Committed ");
    let last = git(&work, &env, &["log", "-1", "--format=%s", "--name-only"]);
    assert_eq!(last, "add a file\n\nnew.txt");
    test.screen.until("the committed file is gone", |screen| {
        !screen.has("Added new.txt")
    });
    assert!(test.screen.has("Changed src/lib.rs, +1 -1"));

    // A whole file goes back.
    test.screen.click("Take back src/lib.rs");
    test.screen.click("Take back");
    until_file(
        &mut test.screen,
        &work.join("src/lib.rs"),
        "// better code\n",
    );
    test.screen.shows("No changes.");
    test.wait(async move { runtime.shutdown().await });
}

/// The label of the row of a session, which can end with more about it.
fn row(screen: &mut Screen, title: &str) -> String {
    screen.shows(title);
    let mut all = screen.text().into_iter();
    all.find(|said| said == title || said.starts_with(&format!("{title}, ")))
        .expect("the list has the session")
}

#[test]
fn a_session_in_a_worktree_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let (work, env) = branch(&root);
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![shell("c1", "echo made > made.txt; echo x > lib.o")]),
        Step::Reply(vec![text("Ok.")]),
    ]);
    let (runtime, plugins) = desktop(&test, &work, &llm, &env);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();

    // The directory is a repository, so the new session can have its own worktree. Its
    // branch starts from the branch that the user chooses.
    test.screen.click("New worktree, off");
    test.screen.click("New branch from feature");
    test.screen.click("main");
    test.screen.shows("New branch from main");
    test.screen.click("Message");
    test.screen.write("Start");
    test.screen.press("enter");
    test.screen.click("Approve");
    test.screen.shows("Answer: Ok.");

    // The agent made the worktree and the branch, and the session works there.
    let trees = git(&work, &env, &["worktree", "list", "--porcelain"]);
    let mut tree = trees
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "));
    let tree = PathBuf::from(tree.next_back().unwrap());
    assert_ne!(tree, work);
    assert_eq!(
        std::fs::read_to_string(tree.join("made.txt")).unwrap(),
        "made\n"
    );
    assert!(!work.join("made.txt").exists());
    // The branch started from `main`: it does not have the commit of `feature`.
    assert_eq!(
        std::fs::read_to_string(tree.join("src/lib.rs")).unwrap(),
        "// code\n"
    );
    test.screen.shows("in a worktree of mh");
    // The list has the session under the repository, and says where it is.
    test.screen.shows("Directory work, 1 sessions, open");
    let name = tree.file_name().unwrap().to_str().unwrap();
    let label = row(&mut test.screen, "Start");
    assert!(
        label.contains(&format!("in the worktree {name}")),
        "{label}"
    );

    // The end of the turn says how many files it changed, and opens the review.
    test.screen.click("Files");
    test.screen.click("Review changes, 1 file changed");
    test.screen.shows("Added made.txt, +1 -0");

    // An `@` lists the files that fit. What git leaves out is not there.
    test.screen.click("Message");
    test.screen.write("look at @li");
    test.screen.shows("File src/list.rs");
    assert!(test.screen.has("File src/lib.rs") && !test.screen.has("File lib.o"));
    test.screen.click("File src/list.rs");
    test.screen.until("the path in the text", |screen| {
        says(screen, "look at src/list.rs ")
    });
    assert!(!test.screen.has("Files that fit"));

    // The page of the settings has the worktree, and takes it away. With what is not
    // committed there, the user has to say it once more.
    test.screen.click("Settings");
    test.screen.click("Worktrees");
    let shown = tree.display().to_string();
    test.screen
        .shows(&format!("Worktree {shown}, a session works in it"));
    test.screen.click(&format!("Remove the worktree {shown}"));
    test.screen.click(&format!("Remove: {shown}"));
    test.screen
        .click(&format!("Remove with its changes: {shown}"));
    test.screen.shows("mh made no worktree.");
    assert!(!tree.exists());
    // The branch stays.
    assert!(!git(&work, &env, &["branch", "--list", "mh/*"]).is_empty());
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn a_directory_without_a_repository() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let env = git_env(&root);
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("note.txt"), "old\n").unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![shell(
            "c1",
            "echo new > note.txt; echo more > more.txt",
        )]),
        Step::Reply(vec![text("Done.")]),
    ]);
    let (runtime, plugins) = desktop(&test, &work, &llm, &env);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.shows("New session");
    test.screen.click("Review");
    test.screen
        .shows("The changes show here when the session has started.");
    test.screen.click("Message");
    test.screen.write("Change it");
    test.screen.press("enter");
    test.screen.click("Approve");
    test.screen.shows("Answer: Done.");

    // No repository: the panel says so, and has what the turn changed.
    test.screen.shows("This directory is in no git repository.");
    test.screen.shows("Changed note.txt, +1 -1");
    test.screen.shows("Added more.txt, +1 -0");
    // The directories of the program are in the working directory here. They are in
    // no snapshot.
    for nothing in ["Uncommitted", "Commit message", "Branch", "mh/"] {
        assert!(!test.screen.has(nothing), "{nothing}");
    }
    test.screen.click("Changed note.txt, +1 -1");
    test.screen.until("the lines", |screen| {
        says(screen, "old") && says(screen, "new")
    });
    // It can go back too, from the snapshot.
    test.screen.click("Take back note.txt");
    test.screen.click("Take back");
    until_file(&mut test.screen, &work.join("note.txt"), "old\n");
    assert!(!work.join(".git").exists());
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn a_server_that_keeps_its_files() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let mut test = Test::new(Screen::new());
    let addr = free_addr();
    let llm = FakeLlm::default();
    llm.push([Step::Reply(vec![text("Hello.")])]);
    let mut server = rpc_server(dir, addr, "agent.service\", \"ui.feed");
    server.push(Arc::new(contrib_core::ContribCore));
    let (of, for_app) = (dir.to_path_buf(), llm.clone());
    let app = test.wait(async move { app(&of, for_app, server).await });

    let (runtime, plugins) = remote(&test, dir, addr);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.shows("Connected");
    test.screen.click("Review");
    test.screen.click("Message");
    test.screen.write("Hi");
    test.screen.press("enter");
    // The conversation works, and the panel says why it has nothing.
    test.screen.shows("Answer: Hello.");
    test.screen
        .shows("This server does not give its files to its clients.");
    assert!(!test.screen.has("Branch "));
    test.wait(async move { runtime.shutdown().await });
    test.wait(async move { app.stop().await });
}
