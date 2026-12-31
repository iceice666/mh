//! The files, the git repository and the snapshots of a session, with the real git.

mod common;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use common::git::{git, git_env, repo};
use common::{App, FakeLlm, Step, app, call, key, opts, plugin, soon, text};
use contract_agent::{Mode, SessionId, SessionOpts, TurnOutcome};
use contract_workspace::{
    ChangeKind, DiffSummary, EntryKind, FileText, LineKind, RestorePoint, Revert, Scope,
    SnapshotId, WorkspaceError, WorkspaceService,
};
use futures_util::StreamExt as _;
use mh_core::{Manifest, Plugin};
use mh_profile::Paths;
use serde_json::json;

struct Setup {
    dir: tempfile::TempDir,
    app: App,
    files: Arc<dyn WorkspaceService>,
    env: Vec<(String, String)>,
    /// The default working directory, which is a repository with one commit.
    work: PathBuf,
}

const FILES: [(&str, &str); 5] = [
    (
        "a.txt",
        "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n",
    ),
    ("src/lib.rs", "pub fn limit() -> u32 {\n    10\n}\n"),
    ("old.txt", "goes away\n"),
    ("moved.txt", "a\nb\nc\nd\ne\nf\ng\nh\n"),
    (".gitignore", "target/\n*.log\n"),
];

async fn setup(llm: FakeLlm, more: Vec<Arc<dyn Plugin>>) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let env = git_env(&root);
    let work = root.join("work");
    repo(&work, &env, &FILES);
    let paths = Paths::under(&root.join("mh"));
    let own: Vec<PathBuf> = paths.all().map(|dir| dir.to_path_buf()).into();
    let workspace =
        workspace_git::WorkspaceGit::new(paths.data.clone(), mh_cli::worktrees(&paths), own);
    let found: Arc<Mutex<Option<Arc<dyn WorkspaceService>>>> = Arc::default();
    let cell = found.clone();
    let probe = plugin(
        Manifest::new("files").requires::<dyn WorkspaceService>(),
        move |ctx| {
            let cell = cell.clone();
            async move {
                *cell.lock().unwrap() = Some(ctx.require::<dyn WorkspaceService>()?);
                Ok(())
            }
        },
    );
    let mut plugins: Vec<Arc<dyn Plugin>> = vec![
        Arc::new(workspace.with_git_env(env.clone())),
        Arc::new(approval_default::ApprovalDefault),
        Arc::new(tool_shell::ToolShell::default()),
        probe,
    ];
    plugins.extend(more);
    let app = app(&root, llm, plugins).await;
    let files = found.lock().unwrap().take().expect("the plugin runs");
    Setup {
        dir,
        app,
        files,
        env,
        work,
    }
}

impl Setup {
    fn git(&self, args: &[&str]) -> String {
        git(&self.work, &self.env, args)
    }

    fn write(&self, name: &str, content: &str) {
        let file = self.work.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.work.join(name)).unwrap()
    }

    /// The changes of a scope as lines: the kind, the path and the counts.
    async fn changes(&self, session: &SessionId, scope: Scope) -> Vec<String> {
        let changes = self.files.changes(session.clone(), scope).await.unwrap();
        let line = |change: &contract_workspace::Change| {
            let kind = match &change.kind {
                ChangeKind::Added => "A".to_string(),
                ChangeKind::Modified => "M".to_string(),
                ChangeKind::Deleted => "D".to_string(),
                ChangeKind::Renamed { from } => format!("R {} ->", from.display()),
            };
            let path = change.path.display();
            format!("{kind} {path} +{} -{}", change.added, change.removed)
        };
        changes.iter().map(line).collect()
    }

    /// Everything in the repository of the user that a snapshot must not touch.
    fn untouched(&self) -> Vec<String> {
        let mut names = Vec::new();
        let mut walk = vec![self.work.join(".git")];
        while let Some(at) = walk.pop() {
            for entry in std::fs::read_dir(&at).unwrap().flatten() {
                match entry.path().is_dir() {
                    true => walk.push(entry.path()),
                    false => names.push(entry.path().display().to_string()),
                }
            }
        }
        names.sort();
        let index = std::fs::read(self.work.join(".git/index")).unwrap();
        vec![
            format!("{index:?}"),
            self.git(&["for-each-ref"]),
            self.git(&["stash", "list"]),
            self.git(&["count-objects", "-v"]),
            self.git(&["diff", "--cached", "--name-status"]),
            names.join("\n"),
        ]
    }

    async fn stop(self) {
        drop(self.files);
        self.app.stop().await;
        drop(self.dir);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_files_of_a_session() {
    let s = setup(FakeLlm::default(), vec![]).await;
    let session = s.app.session("s").await;
    s.write("target/debug/out.o", "object");
    s.write("build.log", "log");
    s.write("notes.swp", "swap");
    s.write("src/Main page.md", "# Main\n");
    s.write("binary.bin", "a\0b");
    std::os::unix::fs::symlink("/etc", s.work.join("link-out")).unwrap();

    let list = |dir: &str| s.files.list(session.clone(), dir.into());
    let top = list("").await.unwrap();
    let names: Vec<(&str, bool)> = top
        .entries
        .iter()
        .map(|e| (e.name.as_str(), e.ignored))
        .collect();
    let expected = [
        (".git", false),
        ("src", false),
        // What git leaves out is listed, with a mark: a directory, a pattern, and a
        // pattern of the settings of the user.
        ("target", true),
        (".gitignore", false),
        ("a.txt", false),
        ("binary.bin", false),
        ("build.log", true),
        ("link-out", false),
        ("moved.txt", false),
        ("notes.swp", true),
        ("old.txt", false),
    ];
    assert_eq!(names, expected);
    assert_eq!(top.entries[1].kind, EntryKind::Dir);
    assert_eq!(top.entries[7].kind, EntryKind::Symlink);
    let src = list("src").await.unwrap();
    assert_eq!(src.entries.len(), 2);

    let read = |path: &str| s.files.read(session.clone(), path.into());
    let FileText::Text { text, is_cut, .. } = read("src/lib.rs").await.unwrap() else {
        panic!("not text");
    };
    assert!(text.starts_with("pub fn limit") && !is_cut);
    assert_eq!(
        read("binary.bin").await.unwrap(),
        FileText::Binary { size: 3 }
    );

    // The names of files, without what git leaves out.
    let find = |query: &str| s.files.find(session.clone(), query.into(), 10);
    let found = find("main").await.unwrap();
    assert_eq!(found, [PathBuf::from("src/Main page.md")]);
    assert_eq!(find("lib").await.unwrap(), [PathBuf::from("src/lib.rs")]);
    for left_out in ["out.o", "build.log", "notes.swp"] {
        assert!(find(left_out).await.unwrap().is_empty(), "{left_out}");
    }
    // A file that is gone is not found, although git still knows it.
    std::fs::remove_file(s.work.join("old.txt")).unwrap();
    assert!(find("old").await.unwrap().is_empty());

    // Nothing outside of the working directory.
    let denied =
        |result: Result<_, WorkspaceError>| matches!(result, Err(WorkspaceError::Denied(_)));
    for outside in [
        "../mh/data/sessions.db",
        "link-out/hosts",
        "../work/../excludes",
    ] {
        assert!(denied(read(outside).await.map(|_| ())), "{outside}");
    }
    assert!(denied(list("..").await.map(|_| ())));
    assert!(denied(list("link-out").await.map(|_| ())));
    let absolute = read("/etc/hosts").await;
    assert!(
        matches!(absolute, Err(WorkspaceError::Invalid(_))),
        "{absolute:?}"
    );
    let unknown = s.files.list(SessionId::new("none"), "".into()).await;
    assert!(matches!(unknown, Err(WorkspaceError::NotFound(_))));

    // A session whose working directory has the directories of mh in it.
    let above = SessionOpts {
        cwd: Some(s.work.parent().unwrap().to_path_buf()),
        ..opts()
    };
    let wide = s
        .app
        .agent
        .create_session(above, key("wide"))
        .await
        .unwrap();
    let inside = s.files.read(wide.clone(), "work/a.txt".into()).await;
    assert!(inside.is_ok());
    for own in [
        "mh/data/sessions.db",
        "mh/config",
        "work/../mh/data/sessions.db",
    ] {
        let read = s.files.read(wide.clone(), own.into()).await.map(|_| ());
        let listed = s.files.list(wide.clone(), own.into()).await.map(|_| ());
        assert!(denied(read) && denied(listed), "{own}");
    }
    s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_review_is_what_git_says() {
    let s = setup(FakeLlm::default(), vec![]).await;
    let session = s.app.session("s").await;
    // A change that is staged, one that is not, a file that is gone, a new name, a new
    // file that git does not know, and one that it leaves out.
    s.write(
        "a.txt",
        "one\n2\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\neleven\n",
    );
    s.git(&["add", "a.txt"]);
    s.write("src/lib.rs", "pub fn limit() -> u32 {\n    20\n}\n");
    std::fs::remove_file(s.work.join("old.txt")).unwrap();
    s.git(&["mv", "moved.txt", "renamed.txt"]);
    s.write("new.txt", "x\ny\n");
    s.write("picture.bin", "a\0b");
    s.write("build.log", "left out");

    let status = s.files.status(session.clone()).await.unwrap().unwrap();
    assert_eq!(status.root, s.work);
    assert_eq!(status.branch.as_deref(), Some("main"));
    assert_eq!((status.base, status.is_mh_worktree), (None, false));

    let changes = s.changes(&session, Scope::Uncommitted).await;
    let expected = [
        "M a.txt +2 -1",
        "A new.txt +2 -0",
        "D old.txt +0 -1",
        "A picture.bin +0 -0",
        "R moved.txt -> renamed.txt +0 -0",
        "M src/lib.rs +1 -1",
    ];
    assert_eq!(changes, expected);
    // The same counts as git, for what git knows.
    let said = s.git(&["diff", "HEAD", "--numstat", "--find-renames"]);
    assert!(
        said.contains("2\t1\ta.txt") && said.contains("1\t1\tsrc/lib.rs"),
        "{said}"
    );

    let diff = |path: &str| {
        s.files
            .diff(session.clone(), Scope::Uncommitted, path.into())
    };
    let of_a = diff("a.txt").await.unwrap();
    assert_eq!(of_a.hunks.len(), 2);
    // Each line as git prints it, with the numbers of both sides.
    let said = s.git(&["diff", "HEAD", "--no-color", "--", "a.txt"]);
    let body: Vec<&str> = said
        .lines()
        .filter(|l| !l.starts_with("@@"))
        .skip(4)
        .collect();
    let ours: Vec<String> = of_a
        .hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .map(|line| {
            let sign = match line.kind {
                LineKind::Context => ' ',
                LineKind::Added => '+',
                LineKind::Removed => '-',
            };
            format!("{sign}{}", line.text)
        })
        .collect();
    assert_eq!(ours, body);
    let changed = &of_a.hunks[0].lines[1..3];
    assert_eq!((changed[0].old, changed[0].new), (Some(2), None));
    assert_eq!((changed[1].old, changed[1].new), (None, Some(2)));
    let last = of_a.hunks[1].lines.last().unwrap();
    assert_eq!(
        (last.old, last.new, last.text.as_str()),
        (None, Some(11), "eleven")
    );

    let new = diff("new.txt").await.unwrap();
    assert_eq!(new.hunks[0].lines.len(), 2);
    assert_eq!(
        diff("picture.bin").await.unwrap().summary,
        Some(DiffSummary::Binary)
    );
    assert!(diff("renamed.txt").await.unwrap().hunks.is_empty());
    assert_eq!(
        diff("old.txt").await.unwrap().hunks[0].lines[0].kind,
        LineKind::Removed
    );
    let outside = diff("../excludes").await;
    assert!(
        matches!(outside, Err(WorkspaceError::Denied(_))),
        "{outside:?}"
    );

    // Nothing names the place where this branch started.
    let branch = s.files.changes(session.clone(), Scope::Branch).await;
    assert!(
        matches!(branch, Err(WorkspaceError::NoScope(_))),
        "{branch:?}"
    );
    // No turn has run.
    let turn = s.files.changes(session.clone(), Scope::LastTurn).await;
    assert!(matches!(turn, Err(WorkspaceError::NoScope(_))), "{turn:?}");

    // A directory that is no repository: an answer, and no error.
    let plain = s.work.parent().unwrap().join("plain");
    std::fs::create_dir(&plain).unwrap();
    std::fs::write(plain.join("a.txt"), "a").unwrap();
    let made = SessionOpts {
        cwd: Some(plain),
        ..opts()
    };
    let other = s
        .app
        .agent
        .create_session(made, key("plain"))
        .await
        .unwrap();
    assert_eq!(s.files.status(other.clone()).await, Ok(None));
    let changes = s.files.changes(other.clone(), Scope::Uncommitted).await;
    assert_eq!(changes, Err(WorkspaceError::NotARepo));
    assert_eq!(
        s.files.find(other.clone(), "a".into(), 5).await.unwrap(),
        [PathBuf::from("a.txt")]
    );
    assert_eq!(
        s.files.list(other, "".into()).await.unwrap().entries.len(),
        1
    );
    s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_branch_is_compared_with_where_it_started() {
    let s = setup(FakeLlm::default(), vec![]).await;
    // The repository gets a remote, and a branch with one commit of its own.
    let origin = s.work.parent().unwrap().join("origin.git");
    git(
        s.work.parent().unwrap(),
        &s.env,
        &["clone", "--quiet", "--bare", "work", "origin.git"],
    );
    s.git(&["remote", "add", "origin", origin.to_str().unwrap()]);
    s.git(&["fetch", "--quiet", "origin"]);
    s.git(&["remote", "set-head", "origin", "main"]);
    s.git(&["switch", "--quiet", "-c", "feature"]);
    s.write("src/lib.rs", "pub fn limit() -> u32 {\n    30\n}\n");
    s.git(&["commit", "--quiet", "--all", "--message", "raise the limit"]);
    s.write("a.txt", "changed\n");

    let session = s.app.session("s").await;
    let status = s.files.status(session.clone()).await.unwrap().unwrap();
    assert_eq!(status.branch.as_deref(), Some("feature"));
    assert_eq!(status.base.as_deref(), Some("origin/main"));
    // The commit of the branch and what is not committed yet.
    let branch = s.changes(&session, Scope::Branch).await;
    assert_eq!(branch, ["M a.txt +1 -10", "M src/lib.rs +1 -1"]);
    assert_eq!(
        s.changes(&session, Scope::Uncommitted).await,
        ["M a.txt +1 -10"]
    );
    // The file goes back to how the branch found it. The commit stays.
    let what = Revert::File {
        scope: Scope::Branch,
        path: "src/lib.rs".into(),
    };
    s.files.revert(session.clone(), what).await.unwrap();
    assert_eq!(s.read("src/lib.rs"), FILES[1].1);
    assert_eq!(s.git(&["log", "--format=%s", "-1"]), "raise the limit");
    s.stop().await;
}

fn shell(id: &str, command: &str) -> contract_llm::Block {
    call(id, "shell", json!({"command": command}))
}

#[tokio::test(flavor = "multi_thread")]
async fn the_last_turn_has_what_a_command_changed() {
    let llm = FakeLlm::default();
    let edit = json!({"path": "a.txt", "old": "two\n", "new": "2\n"});
    llm.push([
        // Looks first. That is no reason for a snapshot.
        Step::Reply(vec![call("1", "read_file", json!({"path": "a.txt"}))]),
        Step::Reply(vec![
            call("2", "edit_file", edit),
            shell(
                "3",
                "printf 'made\\n' > made.txt; rm old.txt; printf 'x' > build.log",
            ),
        ]),
        Step::Reply(vec![text("Done.")]),
        // The next turn only looks.
        Step::Reply(vec![call("4", "read_file", json!({"path": "a.txt"}))]),
        Step::Reply(vec![text("Nothing to do.")]),
        Step::Reply(vec![shell("5", "printf 'again\\n' >> made.txt")]),
        Step::Reply(vec![text("Done again.")]),
    ]);
    let s = setup(llm, vec![]).await;
    // What a snapshot must leave alone: a staged change, a stash, and a change that the
    // user made before the turn.
    s.write("stashed.txt", "in the stash\n");
    s.git(&["add", "stashed.txt"]);
    s.git(&["stash", "--quiet"]);
    s.write("staged.txt", "in the index\n");
    s.git(&["add", "staged.txt"]);
    s.write("src/lib.rs", "pub fn limit() -> u32 {\n    11\n}\n");
    let before = s.untouched();

    let made = SessionOpts {
        mode: Mode::Full,
        ..opts()
    };
    let session = s.app.agent.create_session(made, key("s")).await.unwrap();
    let turn = s.app.prompt(&session, "go").await;
    assert_eq!(s.app.ended(&session, &turn).await, TurnOutcome::Completed);
    assert_eq!(s.read("made.txt"), "made\n");

    // What the tool changed and what the command changed. Not what the user changed
    // before the turn, and not what git leaves out.
    let expected = ["M a.txt +1 -1", "A made.txt +1 -0", "D old.txt +0 -1"];
    assert_eq!(s.changes(&session, Scope::LastTurn).await, expected);
    assert_eq!(
        s.changes(&session, Scope::Turn(turn.clone())).await,
        expected
    );
    let diff = s
        .files
        .diff(session.clone(), Scope::LastTurn, "a.txt".into());
    let diff = diff.await.unwrap();
    assert_eq!(diff.summary, None, "a snapshot is not a binary file");
    let changed: Vec<&str> = diff.hunks[0]
        .lines
        .iter()
        .filter(|line| line.kind != LineKind::Context)
        .map(|line| line.text.as_str())
        .collect();
    assert_eq!(changed, ["two", "2"]);
    // The repository of the user is as it was: no ref, no object, the same index.
    assert_eq!(s.untouched(), before);
    assert!(s.dir.path().join("mh/data/snapshots").is_dir());

    // A turn that changed nothing is not the last one that changed something.
    let looked = s.app.prompt(&session, "look").await;
    s.app.ended(&session, &looked).await;
    assert_eq!(s.changes(&session, Scope::LastTurn).await, expected);
    let nothing = s.files.changes(session.clone(), Scope::Turn(looked)).await;
    assert!(
        matches!(nothing, Err(WorkspaceError::NoScope(_))),
        "{nothing:?}"
    );

    // The user goes on. The turn still has what it had, and "since" has both.
    s.write("after.txt", "by the user\n");
    assert_eq!(
        s.changes(&session, Scope::Turn(turn.clone())).await,
        expected
    );
    let since = s.changes(&session, Scope::SinceTurn(turn.clone())).await;
    assert_eq!(since.len(), 4);
    assert!(since.contains(&"A after.txt +1 -0".to_string()));

    // One hunk back, then a whole file, then a file that the turn removed.
    let what = Revert::Hunk {
        scope: Scope::LastTurn,
        path: "a.txt".into(),
        hunk: diff.hunks[0].clone(),
    };
    s.files.revert(session.clone(), what.clone()).await.unwrap();
    assert_eq!(s.read("a.txt"), FILES[0].1);
    // The lines are not there a second time.
    let again = s.files.revert(session.clone(), what).await;
    assert!(
        matches!(again, Err(WorkspaceError::Conflict(_))),
        "{again:?}"
    );
    for path in ["made.txt", "old.txt"] {
        let what = Revert::File {
            scope: Scope::Turn(turn.clone()),
            path: path.into(),
        };
        s.files.revert(session.clone(), what).await.unwrap();
    }
    assert!(!s.work.join("made.txt").exists());
    assert_eq!(s.read("old.txt"), "goes away\n");
    assert_eq!(s.read("src/lib.rs"), "pub fn limit() -> u32 {\n    11\n}\n");
    assert_eq!(s.untouched(), before);

    // The newest turn that changed something is the last one.
    let third = s.app.prompt(&session, "again").await;
    s.app.ended(&session, &third).await;
    assert_eq!(
        s.changes(&session, Scope::LastTurn).await,
        ["A made.txt +1 -0"]
    );
    let all = Revert::All {
        scope: Scope::LastTurn,
    };
    s.files.revert(session.clone(), all).await.unwrap();
    assert!(!s.work.join("made.txt").exists());
    assert!(
        s.changes(&session, Scope::SinceTurn(third))
            .await
            .is_empty()
    );
    s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_turn_in_a_directory_without_a_repository() {
    let llm = FakeLlm::default();
    llm.push([
        // A file of 11 MB is too large for a snapshot.
        Step::Reply(vec![shell(
            "1",
            "printf 'new\\n' > b.txt; head -c 11000000 /dev/zero > huge.bin; printf 'changed\\n' > a.txt",
        )]),
        Step::Reply(vec![text("Done.")]),
    ]);
    let s = setup(llm, vec![]).await;
    let plain = s.work.parent().unwrap().join("plain");
    std::fs::create_dir_all(plain.join("ignored")).unwrap();
    std::fs::write(plain.join("a.txt"), "a\n").unwrap();
    std::fs::write(plain.join(".gitignore"), "ignored/\n").unwrap();
    std::fs::write(plain.join("ignored/x.txt"), "x").unwrap();
    let made = SessionOpts {
        cwd: Some(plain.clone()),
        mode: Mode::Full,
        ..opts()
    };
    let session = s
        .app
        .agent
        .create_session(made, key("plain"))
        .await
        .unwrap();
    let turn = s.app.prompt(&session, "go").await;
    assert_eq!(s.app.ended(&session, &turn).await, TurnOutcome::Completed);
    let changes = s.changes(&session, Scope::LastTurn).await;
    assert_eq!(changes, ["M a.txt +1 -1", "A b.txt +1 -0"]);
    assert!(plain.join("huge.bin").exists());
    assert!(!plain.join(".git").exists(), "a repository appeared");
    let all = Revert::All {
        scope: Scope::LastTurn,
    };
    s.files.revert(session.clone(), all).await.unwrap();
    assert_eq!(std::fs::read_to_string(plain.join("a.txt")).unwrap(), "a\n");
    assert!(!plain.join("b.txt").exists());
    // What was not in the snapshot is not touched.
    assert!(plain.join("ignored/x.txt").exists() && plain.join("huge.bin").exists());
    s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn changes_go_back_and_some_are_committed() {
    let s = setup(FakeLlm::default(), vec![]).await;
    let session = s.app.session("s").await;
    s.write(
        "a.txt",
        "one\n2\nthree\nfour\nfive\nsix\nseven\neight\nnine\n10\n",
    );
    s.write("src/lib.rs", "pub fn limit() -> u32 {\n    20\n}\n");
    s.write("new.txt", "new\n");
    s.write("other.txt", "other\n");
    s.git(&["add", "other.txt"]);
    std::fs::remove_file(s.work.join("old.txt")).unwrap();

    // One of two hunks: the other change of the file stays.
    let diff = s
        .files
        .diff(session.clone(), Scope::Uncommitted, "a.txt".into());
    let diff = diff.await.unwrap();
    assert_eq!(diff.hunks.len(), 2);
    let what = Revert::Hunk {
        scope: Scope::Uncommitted,
        path: "a.txt".into(),
        hunk: diff.hunks[1].clone(),
    };
    s.files.revert(session.clone(), what).await.unwrap();
    assert_eq!(
        s.read("a.txt"),
        "one\n2\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n"
    );
    // Whole files: one that changed, one that is gone, one that is new and staged.
    for path in ["src/lib.rs", "old.txt", "other.txt"] {
        let what = Revert::File {
            scope: Scope::Uncommitted,
            path: path.into(),
        };
        s.files.revert(session.clone(), what).await.unwrap();
    }
    assert_eq!(s.read("src/lib.rs"), FILES[1].1);
    assert_eq!(s.read("old.txt"), "goes away\n");
    assert!(!s.work.join("other.txt").exists());
    assert_eq!(
        s.changes(&session, Scope::Uncommitted).await,
        ["M a.txt +1 -1", "A new.txt +1 -0"]
    );
    let outside = Revert::File {
        scope: Scope::Uncommitted,
        path: "../excludes".into(),
    };
    let outside = s.files.revert(session.clone(), outside).await;
    assert!(
        matches!(outside, Err(WorkspaceError::Denied(_))),
        "{outside:?}"
    );

    // A commit with one of the two files, although something else is staged.
    s.write("staged.txt", "staged\n");
    s.git(&["add", "staged.txt"]);
    let commit = |message: &str, paths: &[&str]| {
        let paths = paths.iter().map(PathBuf::from).collect();
        s.files.commit(session.clone(), message.to_string(), paths)
    };
    let id = commit("Add a file\n\nWith a body.", &["new.txt"])
        .await
        .unwrap();
    assert_eq!(s.git(&["rev-parse", "HEAD"]), id.0);
    assert_eq!(
        s.git(&["show", "--format=%s", "--name-only", "HEAD"]),
        "Add a file\n\nnew.txt"
    );
    assert_eq!(s.git(&["status", "--porcelain"]), " M a.txt\nA  staged.txt");
    // A file that is gone can be committed too.
    std::fs::remove_file(s.work.join("old.txt")).unwrap();
    commit("Remove", &["old.txt"]).await.unwrap();
    assert_eq!(
        s.git(&["show", "--format=", "--name-status", "HEAD"]),
        "D\told.txt"
    );

    assert!(matches!(
        commit(" ", &["a.txt"]).await,
        Err(WorkspaceError::Invalid(_))
    ));
    assert!(matches!(
        commit("x", &[]).await,
        Err(WorkspaceError::Invalid(_))
    ));
    assert!(matches!(
        commit("x", &["../excludes"]).await,
        Err(WorkspaceError::Denied(_))
    ));
    // A hook that fails: the commit is not made, and the user reads why.
    let hook = s.work.join(".git/hooks/pre-commit");
    std::fs::write(&hook, "#!/bin/sh\necho 'the hook says no' >&2\nexit 1\n").unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let refused = commit("x", &["a.txt"]).await;
    assert_eq!(refused, Err(WorkspaceError::Git("the hook says no".into())));
    s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_in_a_new_worktree() {
    let s = setup(FakeLlm::default(), vec![]).await;
    s.git(&["branch", "other"]);
    let branches = s.files.branches(s.work.clone()).await.unwrap();
    let names: Vec<(&str, bool)> = branches
        .iter()
        .map(|b| (b.name.as_str(), b.is_current))
        .collect();
    assert_eq!(names, [("main", true), ("other", false)]);
    let plain = s.work.parent().unwrap().to_path_buf();
    assert_eq!(
        s.files.branches(plain.clone()).await,
        Err(WorkspaceError::NotARepo)
    );

    let create = |base: &str, name: &str| {
        s.files
            .create_worktree(s.work.clone(), base.to_string(), key(name))
    };
    let made = create("main", "w").await.unwrap();
    // The same request again makes no second one.
    assert_eq!(create("main", "w").await.unwrap(), made);
    assert!(made.branch.starts_with("mh/"));
    assert_eq!((&made.repo, made.base.as_str()), (&s.work, "main"));
    // Next to the data directory of mh, not in it.
    let home = std::fs::canonicalize(s.dir.path()).unwrap();
    assert!(
        made.path.starts_with(home.join("mh/mh-worktrees/work")),
        "{:?}",
        made.path
    );
    assert_eq!(
        git(&made.path, &s.env, &["branch", "--show-current"]),
        made.branch
    );
    assert!(matches!(
        create("nothing", "x").await,
        Err(WorkspaceError::Invalid(_))
    ));
    assert_eq!(
        s.files.list_worktrees().await.unwrap(),
        std::slice::from_ref(&made)
    );

    // The session works there, and counts to the repository that it came from.
    let opts = SessionOpts {
        cwd: Some(made.path.clone()),
        project: Some(s.work.clone()),
        ..opts()
    };
    let session = s.app.agent.create_session(opts, key("s")).await.unwrap();
    let listed = s
        .app
        .agent
        .list_sessions(None, 10)
        .await
        .unwrap()
        .sessions
        .remove(0);
    assert_eq!((&listed.cwd, &listed.project), (&made.path, &s.work));
    let status = s.files.status(session.clone()).await.unwrap().unwrap();
    assert_eq!(status.branch.as_deref(), Some(made.branch.as_str()));
    assert_eq!(
        (status.base.as_deref(), status.is_mh_worktree),
        (Some("main"), true)
    );
    // The branch is compared with the one that it started from.
    std::fs::write(made.path.join("a.txt"), "in the worktree\n").unwrap();
    assert_eq!(s.changes(&session, Scope::Branch).await, ["M a.txt +1 -10"]);
    assert_eq!(
        s.read("a.txt"),
        FILES[0].1,
        "the repository itself is as it was"
    );

    // With changes it does not go away by itself.
    let remove = |force| s.files.remove_worktree(made.path.clone(), force);
    let dirty = remove(false).await;
    assert!(
        matches!(dirty, Err(WorkspaceError::Conflict(_))),
        "{dirty:?}"
    );
    assert!(made.path.exists());
    remove(true).await.unwrap();
    assert!(!made.path.exists());
    assert!(s.files.list_worktrees().await.unwrap().is_empty());
    // The branch stays, and only a worktree of mh can be removed.
    assert!(
        s.git(&["branch", "--list", &made.branch])
            .contains(&made.branch)
    );
    let not_ours = s.files.remove_worktree(s.work.clone(), true).await;
    assert!(matches!(not_ours, Err(WorkspaceError::NotFound(_))));
    assert!(s.work.exists());
    s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_of_a_file_is_a_signal() {
    let s = setup(FakeLlm::default(), vec![]).await;
    let session = s.app.session("s").await;
    let mut changes = s.files.watch(session.clone()).await.unwrap();
    // The watcher needs a moment before it sees anything.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    for n in 0..20 {
        s.write(&format!("many/{n}.txt"), "x");
    }
    assert_eq!(soon(changes.next()).await, Some(()));
    // Many files at once are one signal, or a few. Then it is quiet.
    let more = async {
        let mut count = 0;
        while tokio::time::timeout(std::time::Duration::from_secs(1), changes.next())
            .await
            .is_ok()
        {
            count += 1;
        }
        count
    };
    assert!(soon(more).await <= 2);
    s.write("a.txt", "again");
    assert_eq!(soon(changes.next()).await, Some(()));
    s.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_files_go_back_to_before_a_turn() {
    let llm = FakeLlm::default();
    let change = "printf 'changed\\n' > a.txt; printf 'made\\n' > made.txt; rm old.txt; \
                  printf 'x' > build.log";
    llm.push([
        // The first turn only looks, so it has no snapshot of its own.
        Step::Reply(vec![call("1", "read_file", json!({"path": "a.txt"}))]),
        Step::Reply(vec![text("I looked.")]),
        Step::Reply(vec![shell("2", change)]),
        Step::Reply(vec![text("Done.")]),
        Step::Reply(vec![text("Nothing to do.")]),
        Step::Hang("Thinking"),
    ]);
    let s = setup(llm, vec![]).await;
    let made = SessionOpts {
        mode: Mode::Full,
        ..opts()
    };
    let session = s.app.agent.create_session(made, key("s")).await.unwrap();
    let before = s.untouched();
    let restore = |to: RestorePoint| s.files.restore(session.clone(), to);

    let looked = s.app.prompt(&session, "look").await;
    s.app.ended(&session, &looked).await;
    // Nothing was changed yet, and mh kept nothing.
    let nothing = restore(RestorePoint::BeforeTurn(looked.clone())).await;
    assert!(
        matches!(nothing, Err(WorkspaceError::NoScope(_))),
        "{nothing:?}"
    );

    let turn = s.app.prompt(&session, "change").await;
    s.app.ended(&session, &turn).await;
    // The user changes something too, after the turn.
    s.write("src/lib.rs", "// by the user\n");
    let original = FILES[0].1;
    assert_ne!(s.read("a.txt"), original);

    // Back to before the turn: what it made is gone, what it changed or removed is
    // as it was, and so is what the user changed since then. What git leaves out
    // stays.
    let saved = restore(RestorePoint::BeforeTurn(turn.clone()))
        .await
        .unwrap();
    assert_eq!(s.read("a.txt"), original);
    assert_eq!(s.read("old.txt"), "goes away\n");
    assert_eq!(s.read("src/lib.rs"), FILES[1].1);
    assert!(!s.work.join("made.txt").exists());
    assert_eq!(s.read("build.log"), "x");
    assert!(
        s.changes(&session, Scope::SinceTurn(turn.clone()))
            .await
            .is_empty()
    );

    // The restore can be taken back: everything is as it was a moment ago.
    let again = restore(RestorePoint::Snapshot(saved.clone()))
        .await
        .unwrap();
    assert_eq!(s.read("a.txt"), "changed\n");
    assert_eq!(s.read("made.txt"), "made\n");
    assert_eq!(s.read("src/lib.rs"), "// by the user\n");
    assert!(!s.work.join("old.txt").exists());
    assert_ne!(again, saved);
    // And that again.
    restore(RestorePoint::Snapshot(again)).await.unwrap();
    assert_eq!(s.read("a.txt"), original);

    // The turn that only looked: the files before it are the ones before the next
    // turn.
    restore(RestorePoint::Snapshot(saved)).await.unwrap();
    assert_eq!(s.read("a.txt"), "changed\n");
    restore(RestorePoint::BeforeTurn(looked)).await.unwrap();
    assert_eq!(s.read("a.txt"), original);
    assert!(!s.work.join("made.txt").exists());

    // Nothing of this is in the repository of the user, and the conversation is as it
    // was.
    assert_eq!(s.untouched(), before);
    let unknown = restore(RestorePoint::Snapshot(SnapshotId("0123abcd".into()))).await;
    assert!(
        matches!(unknown, Err(WorkspaceError::NotFound(_))),
        "{unknown:?}"
    );
    let strange = restore(RestorePoint::Snapshot(SnapshotId("../x".into()))).await;
    assert!(
        matches!(strange, Err(WorkspaceError::NotFound(_))),
        "{strange:?}"
    );

    // Not while a turn runs: it can change the files at any moment.
    let idle = s.app.prompt(&session, "nothing").await;
    s.app.ended(&session, &idle).await;
    let running = s.app.prompt(&session, "think").await;
    s.app.streaming(&session).await;
    let busy = restore(RestorePoint::BeforeTurn(turn.clone())).await;
    assert_eq!(busy, Err(WorkspaceError::Busy));
    s.app.agent.cancel(running.clone()).await.unwrap();
    s.app.ended(&session, &running).await;
    restore(RestorePoint::BeforeTurn(turn)).await.unwrap();
    s.stop().await;
}
