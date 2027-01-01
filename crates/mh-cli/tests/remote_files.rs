//! The files and the terminals of a server, over a connection that can be cut.

mod common;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::git::{git, git_env, repo};
use common::remote::{Proxy, free_addr, plugins};
use common::{App, FakeLlm, app, key, opts, plugin, soon};
use contract_agent::{AgentService, SessionId};
use contract_remote::{LinkChanged, LinkState};
use contract_terminal::{
    Bytes, TermItem, TermSize, TermStream, TerminalError, TerminalId, TerminalService,
};
use contract_workspace::{ChangeKind, FileText, Revert, Scope, WorkspaceError, WorkspaceService};
use futures_util::StreamExt as _;
use mh_cli::launch;
use mh_core::{Manifest, Plugin, Runtime};
use mh_profile::Paths;
use term_screen::{Screen, Size};

type Services = (
    Arc<dyn AgentService>,
    Arc<dyn WorkspaceService>,
    Arc<dyn TerminalService>,
);

/// A plugin that keeps the three Services of its side.
fn services(name: &'static str) -> (Arc<dyn Plugin>, Arc<Mutex<Option<Services>>>) {
    let found: Arc<Mutex<Option<Services>>> = Arc::default();
    let cell = found.clone();
    let manifest = Manifest::new(name)
        .requires::<dyn AgentService>()
        .requires::<dyn WorkspaceService>()
        .requires::<dyn TerminalService>();
    let probe = plugin(manifest, move |ctx| {
        let cell = cell.clone();
        async move {
            *cell.lock().unwrap() = Some((
                ctx.require::<dyn AgentService>()?,
                ctx.require::<dyn WorkspaceService>()?,
                ctx.require::<dyn TerminalService>()?,
            ));
            Ok(())
        }
    });
    (probe, found)
}

/// A server with a repository, and a client behind a network that can be cut.
struct Far {
    _dir: tempfile::TempDir,
    app: App,
    proxy: Proxy,
    client: Runtime,
    changes: Arc<Mutex<Vec<LinkState>>>,
    agent: Arc<dyn AgentService>,
    files: Arc<dyn WorkspaceService>,
    terminals: Arc<dyn TerminalService>,
    /// The terminals as the server itself has them.
    near: Arc<dyn TerminalService>,
    env: Vec<(String, String)>,
    work: PathBuf,
}

const FILES: [(&str, &str); 2] = [("a.txt", "one\ntwo\nthree\n"), ("src/lib.rs", "// code\n")];

async fn far(export: &[&str]) -> Far {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let env = git_env(&root);
    let work = root.join("work");
    repo(&work, &env, &FILES);
    let paths = Paths::under(&root.join("mh"));
    let own: Vec<PathBuf> = paths.all().map(|dir| dir.to_path_buf()).into();
    let workspace =
        workspace_git::WorkspaceGit::new(paths.data.clone(), mh_cli::worktrees(&paths), own);
    // A shell without the settings of the person who runs the test.
    let shell = [("HOME", root.to_str().unwrap()), ("PS1", "$ "), ("ENV", "")];
    let shell = shell.map(|(name, value)| (name.to_string(), value.to_string()));
    let terminals = terminal_pty::TerminalPty::default()
        .with_shell("/bin/sh".into())
        .with_env(shell.into());
    let addr = free_addr();
    let export: Vec<String> = export.iter().map(|name| format!("\"{name}\"")).collect();
    let text = format!(
        "[profile]\nplugins = [\"rpc-server\"]\n[plugin.rpc-server]\nbind = \"{addr}\"\n\
         export = [{}]\n",
        export.join(", ")
    );
    let (probe, near) = services("near");
    let mut server: Vec<Arc<dyn Plugin>> = vec![
        Arc::new(workspace.with_git_env(env.clone())),
        Arc::new(terminals),
        Arc::new(approval_default::ApprovalDefault),
        probe,
    ];
    server.extend(plugins(&root.join("server"), &text));
    let app = app(&root, FakeLlm::default(), server).await;
    let (_, _, near) = near.lock().unwrap().take().expect("the plugin runs");

    let proxy = Proxy::start(addr).await;
    let text = format!(
        "[profile]\nplugins = [\"rpc-client\"]\n[plugin.rpc-client]\nurl = \"ws://{}\"\n",
        proxy.addr
    );
    let mut client = plugins(&root.join("client"), &text);
    let changes = Arc::new(Mutex::new(Vec::new()));
    let seen = changes.clone();
    client.push(plugin(Manifest::new("listener"), move |ctx| {
        let seen = seen.clone();
        async move {
            ctx.on::<LinkChanged>(move |change: Arc<LinkChanged>| {
                seen.lock().unwrap().push(change.state.clone());
                async { Ok(()) }
            })?;
            Ok(())
        }
    }));
    let (probe, found) = services("far");
    client.push(probe);
    let client = launch(Runtime::new(), client).await.unwrap();
    let (agent, files, terminals) = found.lock().unwrap().take().expect("the plugin runs");
    Far {
        _dir: dir,
        app,
        proxy,
        client,
        changes,
        agent,
        files,
        terminals,
        near,
        env,
        work,
    }
}

impl Far {
    async fn until(&self, what: impl Fn(&[LinkState]) -> bool) {
        soon(async {
            while !what(&self.changes.lock().unwrap()) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
    }

    async fn cut(&self) {
        self.proxy.cut();
        self.until(|all| matches!(all.last(), Some(LinkState::Reconnecting { .. })))
            .await;
    }

    async fn restore(&self) {
        self.proxy.restore();
        self.until(|all| all.last() == Some(&LinkState::Connected))
            .await;
    }

    async fn session(&self) -> SessionId {
        self.agent.create_session(opts(), key("s")).await.unwrap()
    }

    fn write(&self, name: &str, content: &str) {
        std::fs::write(self.work.join(name), content).unwrap();
    }

    async fn stop(self) {
        self.client.shutdown().await;
        self.app.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pictures_come_from_the_workspace_of_the_server() {
    use contract_workspace::MAX_IMAGE;
    use std::os::unix::fs::symlink;

    let far = far(&["agent.service", "workspace.service"]).await;
    let session = far.session().await;
    let read = |name: &str| far.files.read_image(session.clone(), name.into());
    let gif = include_bytes!("../../../probes/image-input/assets/two.gif");
    std::fs::write(far.work.join("shift.gif"), gif).unwrap();
    let image = read("shift.gif").await.unwrap();
    assert_eq!(image.media_type(), Some("image/gif"));
    assert_eq!(image.0, gif);

    far.write("not.png", "not an image");
    assert!(matches!(
        read("not.png").await,
        Err(WorkspaceError::Invalid(_))
    ));
    let file = std::fs::File::options()
        .write(true)
        .open(far.work.join("shift.gif"))
        .unwrap();
    file.set_len(MAX_IMAGE as u64 + 1).unwrap();
    assert!(matches!(
        read("shift.gif").await,
        Err(WorkspaceError::Invalid(_))
    ));

    std::fs::write(far.work.join("../outside.gif"), gif).unwrap();
    symlink("../outside.gif", far.work.join("link.gif")).unwrap();
    for name in ["../outside.gif", "link.gif"] {
        assert!(matches!(read(name).await, Err(WorkspaceError::Denied(_))));
    }
    far.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_files_of_a_server() {
    let far = far(&["agent.service", "workspace.service"]).await;
    let session = far.session().await;
    let (s, files) = (|| session.clone(), &far.files);

    let listing = files.list(s(), PathBuf::new()).await.unwrap();
    let names: Vec<_> = listing.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, [".git", "src", "a.txt"]);
    let read = files.read(s(), "a.txt".into()).await.unwrap();
    assert!(matches!(read, FileText::Text { ref text, .. } if text == "one\ntwo\nthree\n"));
    assert_eq!(
        files.find(s(), "lib".into(), 10).await.unwrap(),
        [PathBuf::from("src/lib.rs")]
    );
    let status = files.status(s()).await.unwrap().expect("a repository");
    assert_eq!(
        (status.root, status.branch.as_deref()),
        (far.work.clone(), Some("main"))
    );

    // The errors keep their kind on the way.
    let outside = files.read(s(), "../mh/data/sessions.db".into()).await;
    assert!(
        matches!(outside, Err(WorkspaceError::Denied(_))),
        "{outside:?}"
    );
    let nobody = files.list(SessionId::new("nobody"), PathBuf::new()).await;
    assert!(
        matches!(nobody, Err(WorkspaceError::NotFound(_))),
        "{nobody:?}"
    );

    // A change on the server is a signal for the client, and then it is in the review.
    let mut signals = files.watch(s()).await.unwrap();
    far.write("a.txt", "one\n2\nthree\n");
    soon(signals.next()).await.expect("a signal");
    let changes = files.changes(s(), Scope::Uncommitted).await.unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(
        (&changes[0].path, &changes[0].kind),
        (&PathBuf::from("a.txt"), &ChangeKind::Modified)
    );
    let diff = files
        .diff(s(), Scope::Uncommitted, "a.txt".into())
        .await
        .unwrap();
    assert_eq!((diff.hunks.len(), diff.hunks[0].old_start), (1, 1));

    // Without a connection each call fails at once, and nothing is tried again.
    far.cut().await;
    let listed = soon(files.list(s(), PathBuf::new())).await;
    assert!(
        matches!(listed, Err(WorkspaceError::Transport(_))),
        "{listed:?}"
    );
    let undone = files
        .revert(
            s(),
            Revert::All {
                scope: Scope::Uncommitted,
            },
        )
        .await;
    assert!(
        matches!(undone, Err(WorkspaceError::Transport(_))),
        "{undone:?}"
    );
    far.restore().await;
    assert_eq!(
        std::fs::read_to_string(far.work.join("a.txt")).unwrap(),
        "one\n2\nthree\n"
    );

    // The signals go on after the connection is back.
    while tokio::time::timeout(Duration::from_millis(700), signals.next())
        .await
        .is_ok()
    {}
    far.write("new.txt", "new\n");
    soon(signals.next()).await.expect("a signal after the cut");
    let changes = files.changes(s(), Scope::Uncommitted).await.unwrap();
    assert_eq!(changes.len(), 2);

    // The client takes a change back, and commits the other one.
    let back = Revert::File {
        scope: Scope::Uncommitted,
        path: "a.txt".into(),
    };
    files.revert(s(), back).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(far.work.join("a.txt")).unwrap(),
        "one\ntwo\nthree\n"
    );
    let commit = files
        .commit(s(), "add a file".into(), vec!["new.txt".into()])
        .await
        .unwrap();
    let head = git(&far.work, &far.env, &["rev-parse", "HEAD"]);
    assert_eq!(commit.0, head);
    assert!(
        files
            .changes(s(), Scope::Uncommitted)
            .await
            .unwrap()
            .is_empty()
    );

    // This server gives no shell to its clients.
    let refused = far.terminals.list().await;
    assert_eq!(
        refused,
        Err(TerminalError::NotExported("terminal.service".into()))
    );
    far.stop().await;
}

const SIZE: TermSize = TermSize {
    columns: 80,
    lines: 24,
};

/// A window: it draws what a subscription delivers.
struct Window {
    items: TermStream,
    screen: Screen,
    exited: Option<Option<i32>>,
    snapshots: usize,
    is_over: bool,
}

impl Window {
    async fn open(terminals: &Arc<dyn TerminalService>, id: &TerminalId) -> Self {
        let size = Size {
            columns: 1,
            lines: 1,
        };
        Self {
            items: terminals.subscribe(id.clone()).await.unwrap(),
            screen: Screen::new(size),
            exited: None,
            snapshots: 0,
            is_over: false,
        }
    }

    fn take(&mut self, item: TermItem) {
        let grid = |size: TermSize| Size {
            columns: size.columns as usize,
            lines: size.lines as usize,
        };
        match item {
            TermItem::Snapshot { size, data } => {
                self.screen = Screen::new(grid(size));
                self.screen.feed(&data.0);
                self.snapshots += 1;
            }
            TermItem::Output(bytes) => self.screen.feed(&bytes.0),
            TermItem::Resized(size) => self.screen.resize(grid(size)),
            TermItem::Exited(status) => self.exited = Some(status),
        }
        self.screen.replies();
    }

    /// Reads until `is_done`, or panics with what the screen shows.
    async fn until(&mut self, what: &str, is_done: impl Fn(&Self) -> bool) {
        let limit = tokio::time::sleep(Duration::from_secs(20));
        tokio::pin!(limit);
        while !is_done(self) {
            tokio::select! {
                item = self.items.next() => match item {
                    Some(item) => self.take(item),
                    None if self.is_over => panic!("the stream ended before {what}"),
                    None => self.is_over = true,
                },
                () = &mut limit => panic!("no {what} in:\n{}", self.text()),
            }
        }
    }

    async fn shows(&mut self, part: &str) {
        self.until(part, |window| window.text().contains(part))
            .await;
    }

    fn text(&self) -> String {
        self.screen.text().join("\n")
    }
}

async fn type_in(terminals: &Arc<dyn TerminalService>, id: &TerminalId, text: &str) {
    terminals
        .write(id.clone(), Bytes::from(text))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_of_a_server() {
    let far = far(&["agent.service", "terminal.service"]).await;
    let terminals = &far.terminals;
    let id = terminals
        .open(far.work.clone(), SIZE, key("t"))
        .await
        .unwrap();
    // An answer that was lost: the same request gives the same terminal.
    assert_eq!(
        terminals.open(far.work.clone(), SIZE, key("t")).await,
        Ok(id.clone())
    );
    let mut window = Window::open(terminals, &id).await;
    window.shows("$").await;

    // The bytes arrive as they are, in both directions.
    type_in(terminals, &id, "echo $((40+2)) 'caf\u{e9} \u{6f22}'; pwd\n").await;
    window.shows("42 caf\u{e9} \u{6f22}").await;
    window.shows("work").await;
    let wide = TermSize {
        columns: 100,
        lines: 30,
    };
    terminals.resize(id.clone(), wide).await.unwrap();
    type_in(terminals, &id, "stty size\n").await;
    window.shows("30 100").await;
    assert_eq!(window.snapshots, 1);

    // The connection is lost. What the user types then is not sent later: that would
    // be typed two times.
    far.cut().await;
    let typed = soon(terminals.write(id.clone(), Bytes::from("echo lost\n"))).await;
    assert!(
        matches!(typed, Err(TerminalError::Transport(_))),
        "{typed:?}"
    );
    // The shell stays on the server, and goes on.
    let mut near = Window::open(&far.near, &id).await;
    type_in(&far.near, &id, "echo away-$((1+1))\n").await;
    near.shows("away-2").await;

    // The connection is back: the window gets the screen as it is now.
    far.restore().await;
    window
        .until("the screen again", |window| window.snapshots == 2)
        .await;
    window.shows("away-2").await;
    assert!(window.text().contains("30 100") && !window.text().contains("lost"));
    assert_eq!(window.screen.size.columns, 100);
    type_in(terminals, &id, "echo here-$((2+2))\n").await;
    window.shows("here-4").await;
    near.shows("here-4").await;
    assert_eq!(window.text(), near.text());

    let listed = terminals.list().await.unwrap();
    assert_eq!(
        (listed.len(), &listed[0].id, listed[0].size),
        (1, &id, wide)
    );
    // The shell ends, and the subscription with it.
    type_in(terminals, &id, "exit 3\n").await;
    window
        .until("the end", |window| window.exited.is_some())
        .await;
    assert_eq!(window.exited, Some(Some(3)));
    assert_eq!(soon(window.items.next()).await, None);
    terminals.close(id.clone()).await.unwrap();
    assert_eq!(
        terminals.subscribe(id).await.err(),
        Some(TerminalError::NotFound)
    );

    // This server gives no files to its clients.
    let session = far.session().await;
    let refused = far.files.list(session.clone(), PathBuf::new()).await;
    let not_exported = WorkspaceError::NotExported("workspace.service".into());
    assert_eq!(refused.err(), Some(not_exported.clone()));
    assert_eq!(far.files.watch(session).await.err(), Some(not_exported));
    far.stop().await;
}

/// A terminal that is gone while the client was away ends the stream of its window.
#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_that_is_closed_while_the_client_is_away() {
    let far = far(&["agent.service", "terminal.service"]).await;
    let id = far
        .terminals
        .open(far.work.clone(), SIZE, key("t"))
        .await
        .unwrap();
    let mut window = Window::open(&far.terminals, &id).await;
    window.shows("$").await;
    far.cut().await;
    far.near.close(id.clone()).await.unwrap();
    far.restore().await;
    assert_eq!(soon(window.items.next()).await, None);
    assert!(far.terminals.list().await.unwrap().is_empty());
    far.stop().await;
}

/// The client of this machine with a server that somebody started on another one, for
/// example a Linux machine for a client on macOS. It runs only when asked:
///
/// ```sh
/// MH_TEST_SERVER=ws://127.0.0.1:17400 MH_TEST_TOKEN=... \
///     cargo test -p mh-cli --test remote_files -- --ignored
/// ```
///
/// The server exports the three Services, and its directory is a repository with
/// `a.txt` (`alpha`, `beta`, `gamma`) in its one commit.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a server on another machine"]
async fn a_server_on_another_machine() {
    let url = std::env::var("MH_TEST_SERVER").expect("MH_TEST_SERVER names the server");
    let token = std::env::var("MH_TEST_TOKEN").expect("MH_TEST_TOKEN has its token");
    let dir = tempfile::tempdir().unwrap();
    let text =
        format!("[profile]\nplugins = [\"rpc-client\"]\n[plugin.rpc-client]\nurl = \"{url}\"\n");
    let mut client = plugins(&dir.path().join("client"), &text);
    let config = Paths::under(&dir.path().join("client")).config;
    std::fs::write(config.join("token"), token).unwrap();
    let (probe, found) = services("far");
    client.push(probe);
    let client = launch(Runtime::new(), client).await.unwrap();
    let (agent, files, terminals) = found.lock().unwrap().take().expect("the plugin runs");

    let name = format!("far-{}", std::process::id());
    let session = agent.create_session(opts(), key(&name)).await.unwrap();
    let s = || session.clone();
    let status = files.status(s()).await.unwrap().expect("a repository");
    let work = status.root.clone();
    println!("the server works in {}", work.display());

    // A terminal says what kind of machine it is, and changes two files.
    let id = terminals.open(work, SIZE, key(&name)).await.unwrap();
    let mut window = Window::open(&terminals, &id).await;
    type_in(
        &terminals,
        &id,
        "uname -s; git checkout -q -- . ; git clean -qfd\n",
    )
    .await;
    window
        .until("the kind of the system", |window| {
            ["Linux", "Darwin"]
                .iter()
                .any(|kind| window.text().contains(kind))
        })
        .await;
    // The line that the command printed, not the line with the command itself.
    let screen = window.text();
    let is_kind = |line: &&str| line.contains("Linux") || line.contains("Darwin");
    let kind = screen
        .lines()
        .filter(|line| !line.contains("uname"))
        .find(is_kind);
    println!("the server runs on {}", kind.unwrap_or("?").trim());
    let wide = TermSize {
        columns: 100,
        lines: 30,
    };
    terminals.resize(id.clone(), wide).await.unwrap();
    type_in(&terminals, &id, "stty size\n").await;
    window.shows("30 100").await;
    // A program on the whole screen, and back.
    type_in(
        &terminals,
        &id,
        "printf '\\033[?1049h\\033[2J\\033[3;5HFULL-SCREEN'; cat\n",
    )
    .await;
    window.shows("FULL-SCREEN").await;
    type_in(&terminals, &id, "\x04").await;
    type_in(
        &terminals,
        &id,
        "printf '\\033[?1049l'; echo back-$((2+2))\n",
    )
    .await;
    window.shows("back-4").await;
    assert!(window.text().contains("30 100"));

    // The files, and a signal when the shell changes them.
    let listing = files.list(s(), PathBuf::new()).await.unwrap();
    let names: Vec<_> = listing.entries.iter().map(|e| e.name.as_str()).collect();
    assert!(
        names.contains(&"a.txt") && names.contains(&"src"),
        "{names:?}"
    );
    let read = files.read(s(), "a.txt".into()).await.unwrap();
    assert!(matches!(read, FileText::Text { ref text, .. } if text == "alpha\nbeta\ngamma\n"));
    assert_eq!(
        files.find(s(), "lib".into(), 10).await.unwrap(),
        [PathBuf::from("src/lib.rs")]
    );
    let mut signals = files.watch(s()).await.unwrap();
    type_in(
        &terminals,
        &id,
        "printf 'alpha\\nBETA\\ngamma\\n' > a.txt; echo new > new.txt\n",
    )
    .await;
    soon(signals.next()).await.expect("a signal");

    // The review of it: what changed, the lines, one file back, and a commit.
    let changed = |changes: Vec<contract_workspace::Change>| -> Vec<String> {
        let line = |c: &contract_workspace::Change| {
            format!("{} +{} -{}", c.path.display(), c.added, c.removed)
        };
        changes.iter().map(line).collect()
    };
    soon(async {
        loop {
            let changes = files.changes(s(), Scope::Uncommitted).await.unwrap();
            if changed(changes) == ["a.txt +1 -1", "new.txt +1 -0"] {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    let diff = files
        .diff(s(), Scope::Uncommitted, "a.txt".into())
        .await
        .unwrap();
    let lines: Vec<_> = diff.hunks[0]
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect();
    assert_eq!(lines, ["alpha", "beta", "BETA", "gamma"]);
    let back = Revert::File {
        scope: Scope::Uncommitted,
        path: "a.txt".into(),
    };
    files.revert(s(), back).await.unwrap();
    let read = files.read(s(), "a.txt".into()).await.unwrap();
    assert!(matches!(read, FileText::Text { ref text, .. } if text == "alpha\nbeta\ngamma\n"));
    let commit = files
        .commit(s(), "from far".into(), vec!["new.txt".into()])
        .await
        .unwrap();
    type_in(&terminals, &id, "git log -1 --format=%H\n").await;
    window.shows(&commit.0).await;
    assert!(
        files
            .changes(s(), Scope::Uncommitted)
            .await
            .unwrap()
            .is_empty()
    );

    // The server is as it was, for the next run.
    type_in(&terminals, &id, "git reset -q --hard HEAD~1; exit 0\n").await;
    window
        .until("the end", |window| window.exited.is_some())
        .await;
    terminals.close(id).await.unwrap();
    agent.delete_session(session).await.unwrap();
    client.shutdown().await;
}
