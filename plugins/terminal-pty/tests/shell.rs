//! Real shells in real pseudo terminals.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use contract_terminal::{
    Bytes, RequestKey, TermItem, TermSize, TermStream, TerminalError, TerminalId, TerminalService,
};
use futures_util::StreamExt as _;
use mh_core::{Context, Manifest, Plugin, Runtime, async_trait};
use term_screen::alacritty::term::TermMode;
use term_screen::{Screen, Size};
use terminal_pty::TerminalPty;

type Cell = Arc<Mutex<Option<Arc<dyn TerminalService>>>>;

struct Probe(Cell);

#[async_trait]
impl Plugin for Probe {
    fn manifest(&self) -> Manifest {
        Manifest::new("probe").requires::<dyn TerminalService>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        *self.0.lock().unwrap() = Some(ctx.require::<dyn TerminalService>()?);
        let cell = self.0.clone();
        ctx.effect(async move { drop(cell.lock().unwrap().take()) })?;
        Ok(())
    }
}

struct Setup {
    dir: tempfile::TempDir,
    plugin: Arc<TerminalPty>,
    runtime: Runtime,
    terminals: Arc<dyn TerminalService>,
}

const SIZE: TermSize = TermSize {
    columns: 80,
    lines: 24,
};

async fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    // A shell without the settings of the person who runs the test.
    let env = [
        ("HOME", dir.path().to_str().unwrap()),
        ("PS1", "$ "),
        ("ENV", ""),
    ];
    let env = env.map(|(name, value)| (name.to_string(), value.to_string()));
    let plugin = TerminalPty::default()
        .with_shell("/bin/sh".into())
        .with_env(env.into());
    let cell = Cell::default();
    let runtime = Runtime::new();
    let plugin = Arc::new(plugin);
    runtime.add(plugin.clone()).unwrap();
    runtime.add(Arc::new(Probe(cell.clone()))).unwrap();
    runtime.start().await.unwrap();
    let terminals = cell.lock().unwrap().clone().expect("the plugin runs");
    Setup {
        dir,
        plugin,
        runtime,
        terminals,
    }
}

fn key(key: &str) -> RequestKey {
    RequestKey(key.into())
}

/// A window: it draws what a subscription delivers.
struct Window {
    items: TermStream,
    screen: Screen,
    exited: Option<Option<i32>>,
    resized: Vec<TermSize>,
    snapshots: usize,
}

impl Window {
    async fn open(terminals: &Arc<dyn TerminalService>, id: &TerminalId) -> Self {
        Self {
            items: terminals.subscribe(id.clone()).await.unwrap(),
            screen: Screen::new(Size {
                columns: 1,
                lines: 1,
            }),
            exited: None,
            resized: Vec::new(),
            snapshots: 0,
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
            TermItem::Resized(size) => {
                self.screen.resize(grid(size));
                self.resized.push(size);
            }
            TermItem::Exited(status) => self.exited = Some(status),
        }
        // The answers of this side are not sent: the agent has answered already.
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
                    None => panic!("the stream ended before {what}:\n{}", self.text()),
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

async fn write(terminals: &Arc<dyn TerminalService>, id: &TerminalId, text: &str) {
    terminals
        .write(id.clone(), Bytes::from(text))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_holds_off_reload_until_the_shell_exits() {
    let s = setup().await;
    let cwd = s.dir.path().to_path_buf();
    let reload = s.plugin.idle().unwrap();
    assert!(
        s.terminals
            .open(cwd.clone(), SIZE, key("busy"))
            .await
            .is_err()
    );
    drop(reload);
    let id = s.terminals.open(cwd, SIZE, key("pty")).await.unwrap();
    assert!(s.plugin.idle().is_none());
    let mut window = Window::open(&s.terminals, &id).await;
    write(&s.terminals, &id, "exit 0\n").await;
    window.until("the end", |w| w.exited.is_some()).await;
    // The PTY reader drops its lease after sending the exit event.
    tokio::time::timeout(Duration::from_secs(10), async {
        while s.plugin.idle().is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("an exited shell releases its lease even with a window open");
    s.terminals.close(id).await.unwrap();
    drop((s.terminals, window));
    s.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shell_that_outlives_its_windows() {
    let s = setup().await;
    let cwd = std::fs::canonicalize(s.dir.path()).unwrap();
    let id = s.terminals.open(cwd.clone(), SIZE, key("a")).await.unwrap();
    // The same request again opens no second one.
    assert_eq!(
        s.terminals.open(cwd.clone(), SIZE, key("a")).await,
        Ok(id.clone())
    );
    let mut first = Window::open(&s.terminals, &id).await;
    first.shows("$").await;
    assert_eq!(first.screen.size.columns, 80);

    // What the user types arrives, and the shell is in the directory.
    write(&s.terminals, &id, "echo $((40+2)); pwd\n").await;
    first.shows("42").await;
    first
        .shows(cwd.file_name().unwrap().to_str().unwrap())
        .await;

    // A second window starts with the screen as it is, and both see what follows.
    let prompt = |window: &Window| window.text().trim_end().ends_with('$');
    first.until("the next prompt", prompt).await;
    let mut second = Window::open(&s.terminals, &id).await;
    second.until("the next prompt", prompt).await;
    assert_eq!(second.text(), first.text());
    write(&s.terminals, &id, "echo both-$((1+1))\n").await;
    first.shows("both-2").await;
    second.shows("both-2").await;

    // Another size, for the shell and for both windows.
    let wide = TermSize {
        columns: 100,
        lines: 30,
    };
    s.terminals.resize(id.clone(), wide).await.unwrap();
    write(&s.terminals, &id, "stty size\n").await;
    first.shows("30 100").await;
    second.shows("30 100").await;
    assert_eq!(
        (first.resized.clone(), second.screen.size.columns),
        (vec![wide], 100)
    );

    // A program on the whole screen, and a window that comes while it runs.
    write(
        &s.terminals,
        &id,
        "printf '\\033[?1049h\\033[2J\\033[3;5HFULL-SCREEN'; cat\n",
    )
    .await;
    first.shows("FULL-SCREEN").await;
    drop((first, second));
    let mut late = Window::open(&s.terminals, &id).await;
    late.shows("FULL-SCREEN").await;
    assert!(late.screen.term.mode().contains(TermMode::ALT_SCREEN));
    assert_eq!(late.screen.text()[2].trim_start(), "FULL-SCREEN");
    assert!(
        !late.text().contains("both-2"),
        "the other screen is in front"
    );
    // The program ends: what was there before is back, also for the late window.
    write(&s.terminals, &id, "\x04").await;
    write(
        &s.terminals,
        &id,
        "printf '\\033[?1049l'; echo back-$((2+2))\n",
    )
    .await;
    late.shows("back-4").await;
    assert!(late.text().contains("both-2") && late.text().contains("30 100"));
    assert_eq!(late.snapshots, 1);

    let listed = s.terminals.list().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        (&listed[0].id, &listed[0].cwd, listed[0].size),
        (&id, &cwd, wide)
    );
    assert!(!listed[0].has_exited);

    // The shell ends by itself. The terminal stays, so that the user sees how.
    write(&s.terminals, &id, "exit 3\n").await;
    late.until("the end", |window| window.exited.is_some())
        .await;
    assert_eq!(late.exited, Some(Some(3)));
    assert_eq!(late.items.next().await, None);
    assert!(s.terminals.list().await.unwrap()[0].has_exited);
    let mut after = Window::open(&s.terminals, &id).await;
    after
        .until("the end", |window| window.exited.is_some())
        .await;
    assert!(after.text().contains("back-4"));
    // A key for a shell that is gone is no error.
    write(&s.terminals, &id, "x").await;

    s.terminals.close(id.clone()).await.unwrap();
    s.terminals.close(id.clone()).await.unwrap();
    assert!(s.terminals.list().await.unwrap().is_empty());
    let gone = s.terminals.subscribe(id.clone()).await.err();
    assert_eq!(gone, Some(TerminalError::NotFound));
    let written = s.terminals.write(id, Bytes::from("x")).await;
    assert_eq!(written, Err(TerminalError::NotFound));
    s.runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_limits_of_the_terminals() {
    let s = setup().await;
    let cwd = s.dir.path().to_path_buf();
    let open = |name: String| s.terminals.open(cwd.clone(), SIZE, key(&name));
    let nowhere = s
        .terminals
        .open(Path::new("/no/such/dir").into(), SIZE, key("x"));
    assert!(matches!(nowhere.await, Err(TerminalError::Invalid(_))));
    let mut ids = Vec::new();
    for n in 0..16 {
        ids.push(open(format!("t{n}")).await.unwrap());
    }
    assert_eq!(open("one more".into()).await, Err(TerminalError::TooMany));
    // A key that is known still gives its terminal.
    assert_eq!(open("t3".into()).await, Ok(ids[3].clone()));
    s.terminals.close(ids[0].clone()).await.unwrap();
    let again = open("one more".into()).await.unwrap();
    let too_much = Bytes(vec![b'x'; 1024 * 1024 + 1]);
    let written = s.terminals.write(again.clone(), too_much).await;
    assert!(matches!(written, Err(TerminalError::Invalid(_))));

    // A window that does not read gets the screen again, in place of what it missed.
    let mut slow = Window::open(&s.terminals, &again).await;
    slow.shows("$").await;
    write(&s.terminals, &again, "seq 1 200000; echo done-$((3+4))\n").await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    slow.shows("done-7").await;
    assert!(slow.snapshots > 1, "{} snapshots", slow.snapshots);
    assert!(slow.text().contains("200000"));

    // mh stops: the shells end with it.
    let mut open_one = Window::open(&s.terminals, &ids[5]).await;
    let Setup {
        runtime, terminals, ..
    } = s;
    drop((terminals, slow));
    runtime.shutdown().await;
    open_one
        .until("the end", |window| window.exited.is_some())
        .await;
}
