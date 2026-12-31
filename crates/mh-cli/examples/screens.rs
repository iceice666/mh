//! Draws the window of mh into pictures, for a person who wants to see how it looks.
//! The tests in `tests/gui.rs` read what the window says, and see no layout. The
//! pictures show what the mockups in `plans/mockups` show, so that they can be compared.
//!
//!     cargo run -p mh-cli --example screens -- target/screens
//!     cargo run -p mh-cli --example screens -- target/screens-dark dark
//!     cargo run -p mh-cli --example screens -- target/screens light main settings
//!
//! The last one draws only the pictures whose names begin with `main` or `settings`.
//! The model follows a script. Nothing leaves this machine.

#[path = "../tests/common/mod.rs"]
mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use common::git::{git, git_env, repo};
use common::{FakeLlm, Step, call, input, key, opts, plugin, text};
use contract_agent::{
    AgentService, Answer, Effort, Mode, ModelInfo, SessionEvent, SessionId, SessionItem,
    SessionOpts, UserInput, WhenBusy,
};
use contract_auth::{AuthKind, ProviderId, Secret};
use contract_llm::{
    Block, Cost, Image, KeySource, Llm, LlmError, LlmErrorKind, LlmRequest, LlmSink, ModelId,
    ProviderInfo, Reply, Usage,
};
use contract_terminal::{Bytes, TermSize, TerminalService};
use contract_ui::UiShell;
use futures_util::StreamExt as _;
use mh_cli::{BUILT_IN_PROFILES, Host, Table, Window, build, launch};
use mh_core::{Context, Manifest, Plugin, Runtime, async_trait};
use mh_profile::{Paths, Profiles};
use serde_json::json;
use tokio::sync::mpsc;
use ui_native_api::testing::Drawing;

/// Says that this process has a home directory of its own.
const AT_HOME: &str = "MH_PICTURES_AT_HOME";

const MODEL: &str = "openai/gpt-6-luna";

const EVENTS: &str = "pub enum SessionEvent {
    TurnStarted {},
    ModelChanged { model: Option<ModelId> },
    AssistantMessage {
        content: Vec<Block>,
    },
}
";

const SERVICE: &str = "/// What the agent does for a window.
pub trait AgentService {
    async fn set_model(
        &self, session: SessionId,
    ) -> Result<()>;

    /// Starts a turn.
    async fn prompt(
        &self, session: SessionId,
    ) -> Result<()>;
}
";

const NEW_SERVICE: &str = "/// What the agent does for a window.
pub trait AgentService {
    async fn set_model(
        &self, session: SessionId,
    ) -> Result<()>;

    /// Writes `SessionRenamed`.
    async fn rename_session(
        &self, session: SessionId, title: String,
    ) -> Result<()>;

    /// Writes `SessionDeleted`. The log stays.
    async fn delete_session(
        &self, session: SessionId,
    ) -> Result<()>;

    /// Starts a turn.
    async fn prompt(
        &self, session: SessionId,
    ) -> Result<()>;
}
";

const LIST: &str = "fn row(session: &SessionInfo) -> Button {
    let row = Button::new((\"session\", i))
        .label(title(session));
    row.on_click(open)
}
";

const NEW_LIST: &str = "fn row(session: &SessionInfo) -> Button {
    let row = Button::new((\"session\", i))
        .label(title(session))
        .context_menu(move |menu, _, _| {
            menu.item(rename.clone())
                .item(delete.clone())
        });
    row.on_click(open)
}
";

/// A program that takes its time, and one that finds a mistake.
const TESTS: &str = "echo '   Compiling contract-agent v0.1.0'
echo '   Compiling ui-sessions v0.1.0'
echo '    Finished test profile in 14.2s'
echo '     Running unittests src/lib.rs'
echo 'running 2 tests'
echo 'test event::tests::events_survive_the_log ... ok'
exec sleep 60
";
const DEPS: &str = "echo 'contracts/agent may not depend on plugins/ui-sessions'
exit 1
";

/// Shows nothing: the pictures need no notification of the system.
struct Quiet;

impl ui_shell::Notifier for Quiet {
    fn show(&self, _: &str, _: &str, _: ui_shell::Clicked) -> Result<(), String> {
        Ok(())
    }
}

/// The model of the script, with the names and the numbers of real ones.
#[derive(Clone)]
struct Models(FakeLlm);

#[async_trait]
impl Llm for Models {
    async fn call(&self, request: LlmRequest, sink: LlmSink) -> Result<Reply, LlmError> {
        let mut reply = self.0.call(request, sink).await?;
        reply.usage = Usage {
            input: 66_900,
            output: 1_200,
            cost: Some(Cost { usd: 0.14 }),
            ..Usage::default()
        };
        Ok(reply)
    }

    async fn models(&self) -> Vec<ModelInfo> {
        let model = |id: &str, efforts: &[&str], images: &[&str]| ModelInfo {
            id: id.parse().unwrap(),
            context_window: Some(200_000),
            efforts: efforts.iter().map(|e| Effort(e.to_string())).collect(),
            images: Some(images.iter().map(|kind| kind.to_string()).collect()),
        };
        let levels = [
            "low",
            "medium",
            "high",
            "xhigh",
            "max",
            "ultra",
            "persistent",
        ];
        let mut all = vec![
            model(MODEL, &levels, &["image/png"]),
            model("anthropic/claude-haiku-5-5", &[], &["image/png"]),
            model("opencode-go/glm-5.3-flash", &[], &[]),
            model("opencode-go/qwen3.8-flash", &[], &[]),
        ];
        let more = |at| model(&format!("opencode-zen/model-{at}"), &[], &[]);
        all.extend((1..=54).map(more));
        all
    }

    fn default_model(&self) -> Option<ModelId> {
        MODEL.parse().ok()
    }

    fn providers(&self) -> Vec<ProviderInfo> {
        let provider = |id: &str, auth, key| ProviderInfo {
            id: ProviderId::new(id),
            auth,
            key,
        };
        vec![
            provider("openai", AuthKind::Siwc, KeySource::None),
            provider("anthropic", AuthKind::ApiKey, KeySource::Env),
            provider("opencode-go", AuthKind::ApiKey, KeySource::File),
            provider("opencode-zen", AuthKind::ApiKey, KeySource::None),
        ]
    }

    async fn set_api_key(&self, _: ProviderId, _: Option<Secret>) -> Result<(), LlmError> {
        Ok(())
    }
}

#[async_trait]
impl Plugin for Models {
    fn manifest(&self) -> Manifest {
        Manifest::new("fake-llm").provides::<dyn Llm>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        ctx.provide::<dyn Llm>(Arc::new(self.clone()))?;
        Ok(())
    }
}

type Services = (Arc<dyn AgentService>, Arc<dyn UiShell>);

/// The window, and what the pictures need to change it.
struct Studio {
    drawing: Drawing,
    tokio: tokio::runtime::Runtime,
    services: Option<Services>,
    llm: FakeLlm,
    out: PathBuf,
    /// The starts of the names of the pictures to draw. Without any, all are drawn.
    wanted: Vec<String>,
}

impl Studio {
    fn agent(&self) -> Arc<dyn AgentService> {
        self.services.as_ref().expect("the plugins run").0.clone()
    }

    fn shell(&self) -> Arc<dyn UiShell> {
        self.services.as_ref().expect("the plugins run").1.clone()
    }

    /// Waits for work on tokio, while the app loop runs.
    fn wait<T: Send + 'static>(&mut self, work: impl Future<Output = T> + Send + 'static) -> T {
        let work = self.tokio.spawn(work);
        self.drawing.until("end of the work", || work.is_finished());
        self.tokio.block_on(work).unwrap()
    }

    /// Makes a session with this title, and sends its first message.
    fn session(&mut self, title: &str, prompt: UserInput, opts: SessionOpts) -> SessionId {
        let agent = self.agent();
        let title = title.to_string();
        self.wait(async move {
            let id = agent.create_session(opts, key(&title)).await.unwrap();
            let sent = agent.prompt(id.clone(), prompt, key(&title), WhenBusy::Reject);
            sent.await.unwrap();
            let named = agent.rename_session(id.clone(), Some(title));
            named.await.unwrap();
            id
        })
    }

    /// Waits until the turn has ended or needs the user. Allows the requests before
    /// `requests` more have come.
    fn play(&mut self, session: &SessionId, mut requests: usize) {
        let (agent, id) = (self.agent(), session.clone());
        self.wait(async move {
            let mut events = agent.subscribe(id.clone(), None).await.unwrap();
            while let Some(item) = events.next().await {
                let SessionItem::Durable { event, .. } = item else {
                    continue;
                };
                match event {
                    SessionEvent::ApprovalRequested { .. } if requests == 0 => return,
                    SessionEvent::ApprovalRequested { approval, .. } => {
                        requests -= 1;
                        let answer = agent.respond(id.clone(), approval, Answer::approve());
                        answer.await.unwrap();
                    }
                    SessionEvent::TurnEnded { .. } | SessionEvent::QuestionAsked { .. } => return,
                    _ => {}
                }
            }
        });
    }

    /// A session of before: one question and one answer. The user has read it.
    fn old(&mut self, title: &str, opts: SessionOpts, step: Step) -> SessionId {
        self.llm.push([step]);
        let session = self.session(title, input(title), opts);
        self.play(&session, 0);
        self.shell().show_session(Some(session.clone()));
        self.drawing.settle(Duration::from_millis(100));
        session
    }

    fn show(&mut self, session: Option<&SessionId>) {
        self.shell().show_session(session.cloned());
    }

    fn picture(&mut self, name: &str) -> anyhow::Result<()> {
        let mut wanted = self.wanted.iter();
        if !self.wanted.is_empty() && !wanted.any(|start| name.starts_with(start)) {
            return Ok(());
        }
        self.drawing.settle(Duration::from_millis(400));
        let file = self.out.join(format!("{name}.png"));
        self.drawing.picture(&file)?;
        println!("{}", file.display());
        Ok(())
    }
}

/// The steps of the session in the mockup of the window. It stops at a request.
fn rename_and_delete() -> Vec<Step> {
    let read = |id: &str, path: &str| call(id, "read_file", json!({"path": path}));
    let search = |id: &str, what: &str| call(id, "grep", json!({"pattern": what}));
    let thought = "The list takes its title from the first message. A rename must not rewrite \
        that event, so it needs an event of its own that the list reads last.";
    let reasoning = Block::Reasoning {
        data: json!(1),
        summary: thought.into(),
    };
    let steps = [
        ("Add the two events to the session log", "done"),
        (
            "Add rename_session and delete_session to AgentService",
            "done",
        ),
        ("Run the contract tests", "in_progress"),
        ("Update the session list and its menu", "pending"),
    ];
    let steps = steps.map(|(text, status)| json!({"text": text, "status": status}));
    let edit = json!({
        "path": "contracts/agent/src/event.rs",
        "old": "    ModelChanged { model: Option<ModelId> },\n    AssistantMessage {\n",
        "new": "    ModelChanged { model: Option<ModelId> },\n    SessionRenamed { title: String },\n    \
                SessionDeleted {},\n    AssistantMessage {\n",
    });
    vec![
        Step::Think(
            "The list takes its title from the first message.",
            vec![
                reasoning,
                read("r1", "contracts/agent/src/event.rs"),
                read("r2", "contracts/agent/src/lib.rs"),
                read("r3", "plugins/ui-sessions/src/lib.rs"),
                read("r4", "plans/agent.md"),
                read("r5", "ci/test.sh"),
                search("s1", "SessionEvent"),
                search("s2", "fn title"),
            ],
        ),
        Step::Reply(vec![
            text(
                "The title comes from the first user message, so a rename needs its own durable \
                 event. I'll add `SessionRenamed` and `SessionDeleted`, then expose both calls on \
                 the service.",
            ),
            call("p1", "update_plan", json!({"steps": steps})),
            call("e1", "edit_file", edit),
        ]),
        Step::Reply(vec![call(
            "c1",
            "shell",
            json!({"command": "cargo test -p contract-agent -p ui-sessions"}),
        )]),
    ]
}

/// Every kind of tool, and a command that still runs.
fn tools() -> Vec<Step> {
    let shell = |id: &str, command: &str| call(id, "shell", json!({"command": command}));
    let edit = json!({
        "path": "plugins/ui-sessions/src/lib.rs",
        "old": "    row.on_click(open)\n",
        "new": "    row.on_click(open).tooltip(title(session))\n",
    });
    let look = vec![
        call(
            "1",
            "read_file",
            json!({"path": "contracts/agent/src/lib.rs"}),
        ),
        call("2", "list_dir", json!({"path": "plugins/ui-sessions/src"})),
        call(
            "3",
            "read_file",
            json!({"path": "plugins/ui-sessions/src/lib.rs"}),
        ),
    ];
    vec![
        Step::Reply(look),
        Step::Reply(vec![shell("4", "true")]),
        Step::Reply(vec![shell("5", "sh ci/check-deps.sh")]),
        Step::Reply(vec![call("6", "edit_file", edit)]),
        Step::Reply(vec![
            text("The list has its menu. Now I run the tests."),
            shell("7", "sh ci/test.sh"),
        ]),
    ]
}

/// The window of now as a picture for a message.
fn sketch(studio: &mut Studio, file: &Path) -> anyhow::Result<Image> {
    studio.drawing.picture(file)?;
    let drawn = std::fs::read(file)?;
    Ok(Image {
        media_type: "image/png".to_string(),
        data: base64::engine::general_purpose::STANDARD.encode(drawn),
    })
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if std::env::var_os(AT_HOME).is_some() {
        let out = args.first().map_or("target/screens", String::as_str);
        let theme = args.get(1).map_or("light", String::as_str);
        let wanted = args.iter().skip(2).cloned().collect();
        return draw(Path::new(out), theme, wanted);
    }
    // The paths in the pictures begin at the home directory, and git has settings
    // there. So the program runs itself again in an empty one.
    let dir = tempfile::tempdir()?;
    let home = dir.path().canonicalize()?;
    let mut again = Command::new(std::env::current_exe()?);
    let again = again.args(args).env(AT_HOME, "1").env("HOME", &home);
    let status = again.envs(git_env(&home)).status()?;
    anyhow::ensure!(status.success(), "the pictures are not complete");
    Ok(())
}

fn draw(out: &Path, theme: &str, wanted: Vec<String>) -> anyhow::Result<()> {
    std::fs::create_dir_all(out)?;
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let (mh, dotfiles) = (home.join("code/mh"), home.join("dotfiles"));
    for name in ["code/blog", "code/cordis-notes", "code/scratch"] {
        std::fs::create_dir_all(home.join(name))?;
    }
    let files = [
        ("contracts/agent/src/event.rs", EVENTS),
        ("contracts/agent/src/lib.rs", SERVICE),
        ("plugins/ui-sessions/src/lib.rs", LIST),
        ("plans/agent.md", "# Agent\n\nThe log is append-only.\n"),
        ("ci/check-deps.sh", DEPS),
        ("ci/test.sh", TESTS),
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"contracts/*\", \"plugins/*\"]\n",
        ),
        ("README.md", "# mh\n"),
    ];
    let env = git_env(&home);
    repo(&mh, &env, &files);
    repo(&dotfiles, &env, &[("flake.nix", "{ }\n")]);

    let paths = Paths::under(&home.join(".mh"));
    std::fs::create_dir_all(&paths.config)?;
    std::fs::create_dir_all(&paths.state)?;
    let prefs = format!("[appearance]\ntheme = \"{theme}\"\n");
    std::fs::write(paths.config.join("window.toml"), prefs)?;
    // What the user chose the last time.
    let choice = json!({"chat.choice": {"model": MODEL, "effort": "medium"}});
    std::fs::write(paths.state.join("window.json"), choice.to_string())?;

    let drawing = Drawing::new();
    let tokio = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let (closed, _is_closed) = mpsc::unbounded_channel();
    let window = Window {
        ui: drawing.ui.clone(),
        closed,
        notifier: Some(Arc::new(Quiet)),
    };
    let profiles = Profiles {
        builtin: BUILT_IN_PROFILES,
        dir: paths.config.clone(),
    };
    let native = wanted.iter().any(|s| s.starts_with("native"));
    let profile = if native {
        profiles.read("desktop")?
    } else {
        profiles.parse(
            "conversation",
            "[profile]\nextends = \"desktop\"\nremove = [\"ui-inbox\"]\n[plugin.ui-shell]\nnative = false\n",
        )?
    };
    let host = Host::new(paths, mh.clone(), Runtime::new()).with_window(Some(window));
    let is_real = |name: &str| !name.starts_with("llm-");
    let built = build(&Table::built_in(), &profile, &host, is_real);
    let mut plugins = built.map_err(|errors| anyhow::anyhow!("{errors:?}"))?;
    let llm = FakeLlm::default();
    plugins.push(Arc::new(Models(llm.clone())));
    // A shell without the settings of the person who draws the pictures.
    plugins.retain(|plugin| plugin.manifest().name != "terminal-pty");
    let shell_env = [("PS1", "$ "), ("ENV", "")];
    let shell_env = shell_env.map(|(name, value)| (name.to_string(), value.to_string()));
    let terminals = terminal_pty::TerminalPty::default().with_shell("/bin/sh".into());
    plugins.push(Arc::new(terminals.with_env(shell_env.into())));
    let found: Arc<Mutex<Option<Services>>> = Arc::default();
    let cell = found.clone();
    let manifest = Manifest::new("pictures")
        .requires::<dyn AgentService>()
        .requires::<dyn TerminalService>()
        .requires::<dyn UiShell>();
    let cwd = mh.clone();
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
            let typed = Bytes::from("git status --short; echo 'the tests pass'\n");
            terminals.write(id, typed).await?;
            let services = (
                ctx.require::<dyn AgentService>()?,
                ctx.require::<dyn UiShell>()?,
            );
            *cell.lock().unwrap() = Some(services);
            Ok(())
        }
    }));

    let mut studio = Studio {
        drawing,
        tokio,
        services: None,
        llm,
        out: out.to_path_buf(),
        wanted,
    };
    let runtime = studio.wait(launch(host.runtime, plugins))?;
    studio.services = found.lock().unwrap().take();
    let drawn = if native {
        inbox(&mut studio, &mh)
    } else {
        scenes(&mut studio, &mh, &dotfiles)
    };
    studio.services = None;
    studio.wait(async move { runtime.shutdown().await });
    drawn
}

fn inbox(studio: &mut Studio, mh: &Path) -> anyhow::Result<()> {
    let at = || SessionOpts {
        cwd: Some(mh.into()),
        model: MODEL.parse().ok(),
        ..opts()
    };
    studio.drawing.resize(1240., 810.)?;
    studio.picture("native-empty")?;
    studio.llm.push([Step::Reply(vec![text(
        "Removed duplicate matches and added a regression test. All 12 tests passed.",
    )])]);
    let done = studio.session(
        "Fix duplicate entries in session search",
        input("Fix duplicates"),
        at(),
    );
    studio.play(&done, 0);
    studio.llm.push([Step::Reply(vec![call(
        "c",
        "shell",
        json!({"command":"cargo test -p ui-sessions"}),
    )])]);
    let checks = studio.session("Run the session tests", input("Test the changes"), at());
    studio.play(&checks, 0);
    let ask = json!({"question": "Where should archived conversations appear?", "options": [
        {"label": "In Settings", "description":"Keep the sidebar focused on active work."},
        {"label": "In a sidebar folder", "description":"Show archived sessions below the active list."}
    ]});
    studio
        .llm
        .push([Step::Reply(vec![call("q", "ask_user", ask)])]);
    let question = studio.session("Organize the sidebar", input("Add an archive"), at());
    studio.play(&question, 0);
    studio.drawing.settle(Duration::from_millis(500));
    studio.shell().reveal("inbox");
    studio.drawing.settle(Duration::from_millis(150));
    studio.drawing.click("Inspect Organize the sidebar")?;
    studio.picture("native-inbox")?;
    studio.drawing.resize(520., 740.)?;
    studio.picture("native-narrow")?;
    studio.drawing.resize(1240., 810.)?;
    studio.drawing.settle(Duration::from_millis(150));
    studio.drawing.click("Mission Control")?;
    studio.picture("native-missions")?;
    studio.drawing.click("While You Were Away")?;
    studio.picture("native-away")?;
    studio.show(Some(&checks));
    studio.picture("native-chat")?;
    studio.show(Some(&done));
    studio.drawing.settle(Duration::from_millis(150));
    studio.drawing.click("Effort Default")?;
    studio.drawing.click("Set effort to high")?;
    studio.drawing.click("Effort high")?;
    studio.picture("native-effort")
}

fn scenes(studio: &mut Studio, mh: &Path, dotfiles: &Path) -> anyhow::Result<()> {
    let at = |dir: &Path| SessionOpts {
        cwd: Some(dir.to_path_buf()),
        model: MODEL.parse().ok(),
        effort: Some(Effort("medium".into())),
        ..opts()
    };
    let with = |mode: Mode| SessionOpts { mode, ..at(mh) };
    let said = |answer: &str| Step::Reply(vec![text(answer)]);

    // The sessions of before.
    studio.old(
        "Update the flake inputs",
        at(dotfiles),
        said("They are new."),
    );
    let title = "Show the stash count in the prompt";
    studio.old(title, at(dotfiles), said("The prompt shows it."));
    let limit = "The limit of the ChatGPT plan is reached. It resets at 18:40.";
    let limit = Step::Fail(LlmError::new(LlmErrorKind::Refused, limit));
    let failed = studio.old("Bump gpui to the next release", at(mh), limit);
    studio.picture("failed")?;
    let profile = "The parser asks for each table twice, so I changed both places.\n\n\
        - `src/parse.rs` has the loop.\n- `src/table.rs` has the message that names it.\n\n\
        ```rust\nconst DEPTH: usize = 20;\n```\n\nThe tests pass. I did not run the benchmarks.";
    let change = json!({"path": "README.md", "old": "# mh\n", "new": "# mh\n\nAn agent.\n"});
    studio
        .llm
        .push([Step::Reply(vec![call("w", "edit_file", change)])]);
    let done = studio.old(
        "Profile errors for nested tables",
        with(Mode::Full),
        said(profile),
    );
    studio.picture("done")?;
    let undone = git(mh, &[], &["checkout", "--quiet", "--", "README.md"]);
    assert_eq!(undone, "");

    // Nobody has looked at this one.
    studio.show(None);
    let answer = "The digest covers the arguments that the user saw.";
    studio.llm.push([said(answer)]);
    let title = "Explain the approval digest check";
    let explained = studio.session(title, input(title), at(mh));
    studio.play(&explained, 0);

    // One works, with another agent below it.
    let task = json!({"agent": "explore", "task": "Find the openat2 call sites"});
    studio.llm.push([
        Step::Reply(vec![call("t", "task", task)]),
        Step::Hang("I look at the crates that open files."),
    ]);
    let title = "Port tool-fs tests to Linux CI";
    let port = studio.session(title, input(title), at(mh));
    studio.drawing.settle(Duration::from_millis(500));

    // The window of the mockup.
    studio.llm.push(rename_and_delete());
    let first = UserInput {
        images: vec![sketch(studio, &dotfiles.join("sketch.png"))?],
        ..input(
            "Sessions can't be renamed or deleted yet. Add both to AgentService, keep the log \
             append-only, and wire them into the session list.",
        )
    };
    let main = studio.session("Add session rename and delete", first, at(mh));
    studio.play(&main, 1);
    std::fs::write(mh.join("contracts/agent/src/lib.rs"), NEW_SERVICE)?;
    std::fs::write(mh.join("plugins/ui-sessions/src/lib.rs"), NEW_LIST)?;
    let (agent, id) = (studio.agent(), main.clone());
    studio.wait(async move {
        let text = "Also update plans/agent.md when the contract changes";
        let sent = agent.prompt(id, input(text), key(text), WhenBusy::Queue);
        sent.await.unwrap();
    });
    studio.show(Some(&main));
    studio.shell().reveal("review");
    studio.drawing.click("Refresh")?;
    studio.picture("main")?;
    let service = "Changed contracts/agent/src/lib.rs, +10 -0";
    studio.drawing.click(service)?;
    studio.drawing.click("Select Modified line 14")?;
    studio.drawing.click("Add annotation to line 14")?;
    let words = "Deleting should also cancel a turn that still runs.";
    studio.drawing.press("", words)?;
    studio.picture("review")?;
    studio.drawing.click("Cancel")?;
    studio.drawing.click("Commit")?;
    studio.picture("commit")?;
    studio.drawing.click("Commit")?;
    studio.shell().reveal("files");
    studio.drawing.click("Directory contracts, closed")?;
    studio.drawing.click("File README.md")?;
    studio.picture("files")?;
    studio.shell().reveal("tasks");
    studio.picture("tasks")?;
    studio.show(Some(&port));
    studio.picture("task")?;
    studio.shell().reveal("review");

    // What stands in a conversation.
    studio.llm.push(tools());
    let title = "Give the rows of the list a menu";
    let busy = studio.session(title, input(title), with(Mode::Full));
    studio.show(Some(&busy));
    studio.drawing.settle(Duration::from_millis(1500));
    studio.picture("tools")?;
    let options = json!([
        {"label": "Only the row in the list", "description": "The log stays on disk and can come back."},
        {"label": "The log and its tool outputs too", "description": "Nothing can bring it back."},
    ]);
    let ask = json!({"question": "What should deleting a session remove?", "options": options});
    studio
        .llm
        .push([Step::Reply(vec![call("q", "ask_user", ask)])]);
    let title = "Delete a session";
    let asks = studio.session(title, input(title), at(mh));
    studio.play(&asks, 0);
    studio.show(Some(&asks));
    studio.picture("question")?;
    let plan = "1. Add SessionRenamed and SessionDeleted to the log\n\
        2. Add the two calls to AgentService and the RPC methods\n\
        3. Add Rename and Delete to the menu of a session row\n\
        4. Run the contract, remote and GUI tests";
    let propose = call("p", "propose_plan", json!({"plan": plan}));
    studio.llm.push([Step::Reply(vec![propose])]);
    let title = "Plan the rename";
    let plans = studio.session(title, input(title), with(Mode::Plan));
    studio.play(&plans, 0);
    studio.drawing.settle(Duration::from_millis(300));
    studio.show(Some(&plans));
    studio.picture("plan")?;

    // The other parts of the window.
    studio.shell().reveal("terminal");
    studio.picture("terminal")?;
    studio.drawing.press("secondary-j", "")?;
    studio.show(Some(&done));
    studio.drawing.press("secondary-k", "digest")?;
    studio.picture("search")?;
    studio.drawing.press("secondary-a backspace", "")?;
    studio.drawing.press("secondary-shift-p", "")?;
    studio.picture("commands")?;
    studio.drawing.press("escape", "")?;
    // The same commands above the input, after a `/`.
    studio.drawing.click("Message")?;
    studio.drawing.press("", "/the")?;
    studio.picture("slash")?;
    studio.drawing.press("secondary-a backspace", "")?;
    studio.show(None);
    studio.picture("new-session")?;
    studio.drawing.click("Effort medium")?;
    studio.picture("effort-menu")?;
    studio.drawing.click("Set effort to persistent")?;
    studio.picture("effort-other")?;
    studio.drawing.click("Effort persistent")?;
    studio.drawing.click("Set effort to medium")?;
    for (menu, name) in [("Agent default", "menu-agent"), (MODEL, "menu-model")] {
        studio.drawing.click(menu)?;
        studio.picture(name)?;
        studio.drawing.press("escape", "")?;
    }
    studio.drawing.click("Choose the directory")?;
    studio.drawing.press("secondary-a", "~/code/")?;
    studio.picture("new-session-directory")?;
    studio.drawing.press("escape", "")?;

    // A small window: the right side gives its room to the conversation.
    studio.drawing.resize(1000.0, 700.0)?;
    studio.show(Some(&main));
    studio.picture("small")?;
    studio.drawing.resize(760.0, 700.0)?;
    studio.picture("smaller")?;
    studio.shell().reveal("settings.accounts");
    studio.picture("small-settings")?;
    studio.drawing.press("escape", "")?;
    studio.drawing.resize(1440.0, 900.0)?;

    for page in [
        "general",
        "appearance",
        "shortcuts",
        "notifications",
        "accounts",
        "permissions",
        "worktrees",
        "archived",
    ] {
        studio.shell().reveal(&format!("settings.{page}"));
        studio.picture(&format!("settings-{page}"))?;
    }
    drop((failed, explained));
    Ok(())
}
