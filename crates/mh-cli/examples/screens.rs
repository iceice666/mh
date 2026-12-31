//! Draws the window of mh into pictures, for a person who wants to see how it looks.
//! The tests in `tests/gui.rs` read what the window says, and see no layout.
//!
//!     cargo run -p mh-cli --example screens -- target/screens
//!
//! The model follows a script. Nothing leaves this machine.

#[path = "../tests/common/mod.rs"]
mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{FakeLlm, Step, call, input, key, opts, plugin, text};
use contract_agent::{
    AgentService, Answer, Effort, ModelInfo, Prompted, SessionEvent, SessionId, SessionItem,
    WhenBusy,
};
use contract_llm::Block;
use contract_terminal::{Bytes, TermSize, TerminalService};
use contract_ui::UiShell;
use futures_util::StreamExt as _;
use mh_cli::{BUILT_IN_PROFILES, Host, Table, Window, build, launch};
use mh_core::{Manifest, Runtime};
use mh_profile::{Paths, Profiles};
use serde_json::json;
use tokio::sync::mpsc;
use ui_native_api::testing::Drawing;

/// Shows nothing: the pictures need no notification of the system.
struct Quiet;

impl ui_shell::Notifier for Quiet {
    fn show(&self, _: &str, _: &str, _: ui_shell::Clicked) -> Result<(), String> {
        Ok(())
    }
}

type Services = (Arc<dyn AgentService>, Arc<dyn UiShell>);

const ANSWER: &str = "The limit was in two places, so I changed both.\n\n\
- `src/lib.rs` has the number.\n- `src/tool.rs` has the message that names it.\n\n\
```rust\nconst LIMIT: usize = 20;\n```\n\nThe tests pass. I did not run the benchmarks.";

fn script(llm: &FakeLlm) -> mpsc::UnboundedSender<String> {
    let read = |id: &str, path: &str| call(id, "read_file", json!({"path": path}));
    let reasoning = Block::Reasoning {
        data: json!(1),
        summary: "The limit is a constant. I look for it in the library and in the tool.".into(),
    };
    let edit = json!({
        "path": "src/lib.rs",
        "old": "const LIMIT: usize = 10;\n",
        "new": "const LIMIT: usize = 20;\n",
    });
    let (parts, slow) = mpsc::unbounded_channel();
    llm.push([
        Step::Think(
            "The limit is a constant. I look for it in the library and in the tool.",
            vec![
                reasoning,
                read("1", "src/lib.rs"),
                read("2", "src/tool.rs"),
                call("3", "list_dir", json!({"path": "src"})),
            ],
        ),
        Step::Reply(vec![
            text("I found it. I change the number first."),
            call("4", "edit_file", edit),
        ]),
        Step::Priced(vec![text(ANSWER)], 0.0),
        // The second turn stops at a question.
        Step::Reply(vec![
            text("I run the tests to be sure."),
            call("5", "shell", json!({"command": "cargo test --workspace"})),
        ]),
        Step::Slow(slow),
    ]);
    parts
}

fn main() -> anyhow::Result<()> {
    let out = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "target/screens".to_string());
    let out = PathBuf::from(out);
    std::fs::create_dir_all(&out)?;
    let dir = tempfile::tempdir()?;
    let work = dir.path().join("limits");
    std::fs::create_dir_all(work.join("src"))?;
    std::fs::write(work.join("src/lib.rs"), "const LIMIT: usize = 10;\n")?;
    std::fs::write(work.join("src/tool.rs"), "// The limit is 10.\n")?;

    let mut drawing = Drawing::new();
    let tokio = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let (closed, _is_closed) = mpsc::unbounded_channel();
    let window = Window {
        ui: drawing.ui.clone(),
        closed,
        notifier: Some(Arc::new(Quiet)),
    };

    let llm = FakeLlm::default();
    let model = |id: &str, efforts: &[&str]| ModelInfo {
        id: id.parse().unwrap(),
        context_window: Some(200_000),
        efforts: efforts.iter().map(|e| Effort(e.to_string())).collect(),
        images: Vec::new(),
    };
    *llm.models.lock().unwrap() = vec![
        model("fake/default", &["low", "medium", "high"]),
        model("fake/small", &[]),
    ];
    let reply = script(&llm);

    let paths = Paths::under(&dir.path().join("mh"));
    std::fs::create_dir_all(&paths.config)?;
    let profiles = Profiles {
        builtin: BUILT_IN_PROFILES,
        dir: paths.config.clone(),
    };
    let profile = profiles.read("desktop")?;
    let host = Host::new(paths, work.clone(), Runtime::new()).with_window(Some(window));
    let wanted = |name: &str| !name.starts_with("llm-");
    let built = build(&Table::built_in(), &profile, &host, wanted);
    let mut plugins = built.map_err(|errors| anyhow::anyhow!("{errors:?}"))?;
    plugins.push(Arc::new(llm.clone()));
    // A shell without the settings of the person who draws the pictures.
    plugins.retain(|plugin| plugin.manifest().name != "terminal-pty");
    let home = dir.path().display().to_string();
    let shell_env = [("HOME", home.as_str()), ("PS1", "$ "), ("ENV", "")];
    let shell_env = shell_env.map(|(name, value)| (name.to_string(), value.to_string()));
    let terminals = terminal_pty::TerminalPty::default().with_shell("/bin/sh".into());
    plugins.push(Arc::new(terminals.with_env(shell_env.into())));
    let found: Arc<Mutex<Option<Services>>> = Arc::default();
    let cell = found.clone();
    let manifest = Manifest::new("pictures")
        .requires::<dyn AgentService>()
        .requires::<dyn TerminalService>()
        .requires::<dyn UiShell>();
    let cwd = work.clone();
    plugins.push(plugin(manifest, move |ctx| {
        let (cell, cwd) = (cell.clone(), cwd.clone());
        async move {
            // The panel lists the terminals that run when it is made.
            let terminals = ctx.require::<dyn TerminalService>()?;
            let size = TermSize {
                columns: 100,
                lines: 12,
            };
            let id = terminals.open(cwd, size, key("terminal")).await?;
            let typed = Bytes::from("ls -l src; echo 'the tests pass'\n");
            terminals.write(id, typed).await?;
            let services = (
                ctx.require::<dyn AgentService>()?,
                ctx.require::<dyn UiShell>()?,
            );
            *cell.lock().unwrap() = Some(services);
            Ok(())
        }
    }));

    // Waits for work on tokio, while the app loop runs.
    fn wait<T: Send + 'static>(
        drawing: &mut Drawing,
        tokio: &tokio::runtime::Runtime,
        work: impl Future<Output = T> + Send + 'static,
    ) -> T {
        let work = tokio.spawn(work);
        drawing.until("end of the work", || work.is_finished());
        tokio.block_on(work).unwrap()
    }
    let runtime = wait(&mut drawing, &tokio, launch(host.runtime, plugins))?;
    let (agent, shell) = found.lock().unwrap().take().expect("the plugins run");
    let picture = |drawing: &mut Drawing, name: &str| -> anyhow::Result<()> {
        drawing.settle(Duration::from_millis(400));
        let file: &Path = &out.join(name);
        drawing.picture(file)?;
        println!("{}", file.display());
        Ok(())
    };

    picture(&mut drawing, "new-session.png")?;

    // A turn with every kind of row, which ends.
    let of = agent.clone();
    let session: SessionId = wait(&mut drawing, &tokio, async move {
        let session = of.create_session(opts(), key("s")).await.unwrap();
        let prompt = input("Raise the limit to 20, in the library and in its message.");
        let sent = of.prompt(session.clone(), prompt, key("one"), WhenBusy::Reject);
        sent.await.unwrap();
        let mut events = of.subscribe(session.clone(), None).await.unwrap();
        while let Some(item) = events.next().await {
            let SessionItem::Durable { event, .. } = item else {
                continue;
            };
            match event {
                SessionEvent::ApprovalRequested { approval, .. } => {
                    let answer = of.respond(session.clone(), approval, Answer::approve());
                    answer.await.unwrap();
                }
                SessionEvent::TurnEnded { .. } => break,
                _ => {}
            }
        }
        session
    });
    shell.show_session(Some(session.clone()));
    picture(&mut drawing, "conversation.png")?;
    for (view, name) in [("review", "review.png"), ("files", "files.png")] {
        shell.reveal(view);
        picture(&mut drawing, name)?;
    }

    // The search finds what was said, not only the titles.
    drawing.press("secondary-k", "limit")?;
    picture(&mut drawing, "search.png")?;
    drawing.press("secondary-a backspace", "")?;
    shell.show_session(Some(session.clone()));

    // The next turn waits for an answer.
    let (of, id) = (agent.clone(), session.clone());
    wait(&mut drawing, &tokio, async move {
        let prompt = input("Run the tests.");
        let sent = of.prompt(id.clone(), prompt, key("two"), WhenBusy::Reject);
        sent.await.unwrap();
        let mut events = of.subscribe(id, None).await.unwrap();
        while let Some(item) = events.next().await {
            let is_request = matches!(
                item,
                SessionItem::Durable {
                    event: SessionEvent::ApprovalRequested { .. },
                    ..
                }
            );
            if is_request {
                break;
            }
        }
    });
    picture(&mut drawing, "approval.png")?;

    // Messages that wait while the model writes.
    let (of, id) = (agent.clone(), session.clone());
    wait(&mut drawing, &tokio, async move {
        let mut events = of.subscribe(id.clone(), None).await.unwrap();
        let mut approval = None;
        while let Some(item) = events.next().await {
            match item {
                SessionItem::Durable {
                    event: SessionEvent::ApprovalRequested { approval: id, .. },
                    ..
                } => approval = Some(id),
                SessionItem::Snapshot(_) => break,
                _ => {}
            }
        }
        let answer = of.respond(id.clone(), approval.unwrap(), Answer::approve());
        answer.await.unwrap();
        for (text, busy) in [
            ("Also update the README.", WhenBusy::Queue),
            ("Only the unit tests, please.", WhenBusy::Steer),
        ] {
            let sent = of.prompt(id.clone(), input(text), key(text), busy).await;
            assert!(matches!(sent, Ok(Prompted::Queued(_))), "{sent:?}");
        }
    });
    reply.send("All 212 tests pass. The slowest one ".to_string())?;
    picture(&mut drawing, "queue.png")?;

    for (page, name) in [
        ("settings.appearance", "settings-appearance.png"),
        ("settings.shortcuts", "settings-shortcuts.png"),
        ("settings.accounts", "settings-accounts.png"),
        ("settings.permissions", "settings-permissions.png"),
        ("settings.worktrees", "settings-worktrees.png"),
    ] {
        shell.reveal(page);
        picture(&mut drawing, name)?;
    }

    drop(reply);
    drop((agent, shell));
    wait(
        &mut drawing,
        &tokio,
        async move { runtime.shutdown().await },
    );
    Ok(())
}
