//! The window, in an app of gpui without a display.

mod common;
#[path = "../../siwc/tests/provider/mod.rs"]
mod provider;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use auth_siwc::AuthSiwc;
use common::remote::{Proxy, TOKEN, free_addr, rpc_server};
use common::{FakeLlm, Step, app, call, key, plugin, text};
use contract_auth::{AuthService, ProviderId};
use contract_ui::{Action, Command, DataContribution, StatusItem, UiRegistry};
use mh_cli::{BUILT_IN_PROFILES, Host, Table, Window, build, launch};
use mh_core::{Manifest, Plugin, PluginState, Runtime};
use mh_profile::{Paths, Profiles};
use provider::Provider;
use serde_json::json;
use tokio::sync::mpsc;
use ui_auth::UiAuth;
use ui_native_api::testing::Screen;

struct Test {
    screen: Screen,
    tokio: tokio::runtime::Runtime,
    window: Window,
    closed: mpsc::UnboundedReceiver<()>,
}

type Plugins = Vec<Arc<dyn Plugin>>;

impl Test {
    fn new(screen: Screen) -> Self {
        let (send, closed) = mpsc::unbounded_channel();
        let tokio = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build();
        let window = Window {
            ui: screen.ui.clone(),
            closed: send,
        };
        Self {
            screen,
            tokio: tokio.unwrap(),
            window,
            closed,
        }
    }

    /// Waits for work on tokio, while the app loop runs.
    fn wait<T: Send + 'static>(&mut self, work: impl Future<Output = T> + Send + 'static) -> T {
        let work = self.tokio.spawn(work);
        self.screen.until("end of the work", |_| work.is_finished());
        self.tokio.block_on(work).unwrap()
    }

    /// The plugins of a profile, with a model that follows a script.
    fn plugins(&self, dir: &Path, name: &str, llm: &FakeLlm) -> (Runtime, Plugins) {
        let paths = Paths::under(&dir.join("mh"));
        std::fs::create_dir_all(&paths.config).unwrap();
        let profiles = Profiles {
            builtin: BUILT_IN_PROFILES,
            dir: paths.config.clone(),
        };
        let profile = profiles.read(name).unwrap();
        let host = Host::new(paths, dir.to_path_buf(), Runtime::new());
        let host = host.with_window(Some(self.window.clone()));
        let wanted = |name: &str| !name.starts_with("llm-");
        let mut plugins = build(&Table::built_in(), &profile, &host, wanted).unwrap();
        plugins.push(Arc::new(llm.clone()));
        (host.runtime, plugins)
    }
}

fn active(runtime: &Runtime, name: &str) -> PluginState {
    let mut all = runtime.status().into_iter();
    all.find(|plugin| plugin.name == name).unwrap().state
}

const UI: [&str; 5] = ["ui-auth", "ui-chat", "ui-sessions", "ui-shell", "ui-status"];

#[test]
fn a_conversation_on_the_desktop() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![call("c", "shell", json!({"command": "echo it-ran"}))]),
        Step::Reply(vec![text("All **done**.")]),
        Step::Hang("thinking"),
    ]);
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.shows("New session");
    // Nothing happens without a text.
    test.screen.press("enter");
    test.screen.write("Say it");
    test.screen.press("enter");
    test.screen.shows("You: Say it");
    // The user sees the whole call before the decision.
    test.screen.shows("echo it-ran");
    test.screen.click("Approve");
    test.screen.shows("Answer: All **done**.");
    assert!(test.screen.has("Tool shell, done"));
    test.screen.shows("fake/default");
    test.screen.shows("Context 11");
    // The list has it, and the input is empty again.
    test.screen.click("Say it");
    assert_eq!(llm.requests.lock().unwrap().len(), 2);
    test.screen.write("More");
    test.screen.press("enter");
    test.screen.shows("Answer: thinking");
    test.screen.click("Stop");
    test.screen.shows("The turn was cancelled");
    test.wait(async move { runtime.shutdown().await });
    assert_eq!(test.screen.windows(), 0);
}

#[test]
fn a_plugin_of_the_window_is_stopped_and_started() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    llm.push([Step::Reply(vec![text("Hello.")])]);
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.write("Hi");
    test.screen.press("enter");
    test.screen.shows("Context 11");
    let run = |test: &mut Test, command: &str| {
        test.screen.press("secondary-shift-p");
        test.screen
            .until("commands", |screen| screen.has("Run a command"));
        test.screen.write(command);
        test.screen.press("enter");
    };
    run(&mut test, "stop the plugin ui-status");
    test.screen
        .until("end of the item", |s| !s.has("Context 11"));
    // `Disabled` and not `Unclean`: no task and no Service was left.
    let state = || active(&runtime, "ui-status");
    test.screen
        .until("end", |_| state() == PluginState::Disabled);
    assert!(test.screen.has("Answer: Hello."));
    run(&mut test, "start the plugin ui-status");
    test.screen.shows("Context 11");
    assert_eq!(active(&runtime, "ui-status"), PluginState::Active);

    // Nobody could start this one again.
    test.screen.press("secondary-shift-p");
    test.screen.write("plugin ui-shell");
    test.screen.press("enter escape");
    assert_eq!(active(&runtime, "ui-shell"), PluginState::Active);

    // The whole window.
    let of = runtime.clone();
    test.wait(async move { of.disable("ui-shell").await })
        .unwrap();
    assert_eq!(test.screen.windows(), 0);
    assert_eq!(active(&runtime, "ui-shell"), PluginState::Disabled);
    assert_eq!(active(&runtime, "ui-chat"), PluginState::Pending);
    let of = runtime.clone();
    test.wait(async move { of.enable("ui-shell").await })
        .unwrap();
    assert_eq!(test.screen.windows(), 1);
    for name in UI {
        assert_eq!(active(&runtime, name), PluginState::Active, "{name}");
    }
    test.screen.click("Hi");
    test.screen.shows("Answer: Hello.");

    // The program stops when the user closes the window.
    assert!(test.closed.try_recv().is_err());
    test.screen.close();
    test.screen
        .until("message", |_| test.closed.try_recv().is_ok());
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn without_a_display_server() {
    let dir = tempfile::tempdir().unwrap();
    let mut test = Test::new(Screen::without_connection());
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &FakeLlm::default());
    let of = runtime.clone();
    let start = async move {
        for plugin in plugins {
            of.add(plugin).unwrap();
        }
        of.start().await.unwrap();
    };
    test.wait(start);
    let status = runtime.status().into_iter().find(|p| p.name == "ui-shell");
    let status = status.unwrap();
    assert_eq!(status.state, PluginState::Failed);
    let error = status.error.unwrap();
    assert!(error.contains("cannot open a window"), "{error}");
    assert_eq!(test.screen.windows(), 0);
    assert_eq!(active(&runtime, "agent-default"), PluginState::Active);
    test.wait(async move { runtime.shutdown().await });
}

#[test]
fn a_directory_for_a_new_session() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("only-here.txt"), "").unwrap();
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    let list = || Step::Reply(vec![call("c", "list_dir", json!({}))]);
    llm.push([list(), Step::Reply(vec![text("Seen.")])]);
    let (runtime, plugins) = test.plugins(dir.path(), "desktop", &llm);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    test.screen.click("Directory");
    test.screen.write(project.join("nope").to_str().unwrap());
    // Enter goes on to the message.
    test.screen.press("enter");
    test.screen.write("Look");
    test.screen.press("enter");
    test.screen.shows("the working directory cannot be used");
    // The message is still there. Only the directory has to be corrected.
    test.screen.click("Directory");
    test.screen.press("secondary-a");
    test.screen.write(project.to_str().unwrap());
    test.screen.press("enter");
    test.screen.press("enter");
    test.screen.shows("Answer: Seen.");
    let seen = format!("{:?}", llm.last_request().messages);
    assert!(seen.contains("only-here.txt"), "{seen}");
    let real = std::fs::canonicalize(&project).unwrap();
    test.screen.shows(&format!("Directory {}", real.display()));

    // The next session can take the same one from the menu.
    test.screen.click("New session");
    test.screen.click("Directory");
    test.screen.press("secondary-a");
    test.screen.press("backspace");
    test.screen.click("Recent");
    test.screen.press("down");
    test.screen.press("enter");
    test.screen.shows(&real.display().to_string());
    test.wait(async move { runtime.shutdown().await });
}

/// A daemon has no directory. The user walks to one on the machine of the agent.
#[test]
fn a_walk_through_the_directories_of_a_server() {
    let dir = tempfile::tempdir().unwrap();
    let dir = std::fs::canonicalize(dir.path()).unwrap();
    for name in ["code/first", "code/second/src", "code/.git", "music"] {
        std::fs::create_dir_all(dir.join("files").join(name)).unwrap();
    }
    let mut test = Test::new(Screen::new());
    let llm = FakeLlm::default();
    llm.push([Step::Reply(vec![text("Hello.")])]);
    let addr = free_addr();
    let mut paths = Paths::under(&dir.join("server/mh"));
    std::fs::create_dir_all(&paths.config).unwrap();
    std::fs::write(paths.config.join("token"), format!("{TOKEN}\n")).unwrap();
    let block = format!("[plugin.rpc-server]\nbind = \"{addr}\"\n");
    let profile = format!("[profile]\nextends = \"server\"\n{block}");
    std::fs::write(paths.config.join("server.toml"), profile).unwrap();
    let profiles = Profiles {
        builtin: BUILT_IN_PROFILES,
        dir: std::mem::take(&mut paths.config),
    };
    paths.config = profiles.dir.clone();
    let profile = profiles.read("server").unwrap();
    let host = Host::new(paths, dir.clone(), Runtime::new()).without_directory();
    let wanted = |name: &str| !name.starts_with("llm-");
    let mut plugins = build(&Table::built_in(), &profile, &host, wanted).unwrap();
    plugins.push(Arc::new(llm.clone()));
    let server = test.wait(launch(host.runtime, plugins)).unwrap();

    let (runtime, plugins) = remote(&test, &dir, addr);
    let client = test.wait(launch(runtime, plugins)).unwrap();
    // It is the first session, so the browser is open, in the home directory.
    let home = std::fs::canonicalize(std::env::home_dir().unwrap()).unwrap();
    test.screen.shows(&format!("In {}", home.display()));
    let field = |test: &mut Test, text: &str| {
        test.screen.click("Directory");
        test.screen.press("secondary-a");
        test.screen.write(text);
    };
    // A part of a name shows what fits.
    let files = dir.join("files");
    field(&mut test, &format!("{}/co", files.display()));
    test.screen.shows("Open code");
    assert!(!test.screen.has("Open music"));
    test.screen.click("Open code");
    test.screen.shows("Open first");
    assert!(!test.screen.has("Open .git"));
    test.screen.click("Open second");
    test.screen.shows("Open src");
    test.screen.click("Up");
    test.screen.shows("Open first");
    test.screen.click("Up");
    test.screen.shows("Open music");
    field(&mut test, &format!("{}/nope/x", files.display()));
    test.screen.shows("the working directory cannot be used");
    field(&mut test, &format!("{}/code/second", files.display()));
    test.screen.shows("Open src");
    // The focus goes to the message.
    test.screen.click("Use this directory");
    assert!(!test.screen.has("Open src"));
    test.screen.write("Hi");
    test.screen.press("enter");
    test.screen.shows("Answer: Hello.");
    let chosen = files.join("code/second");
    test.screen
        .shows(&format!("Directory {}", chosen.display()));
    // The next session begins with the same one.
    test.screen.click("New session");
    test.screen.shows(&chosen.display().to_string());
    assert!(!test.screen.has("Open src"));
    test.wait(async move { client.shutdown().await });
    test.wait(async move { server.shutdown().await });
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

#[test]
fn a_window_for_a_server() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let mut test = Test::new(Screen::new());
    let addr = free_addr();
    let llm = FakeLlm::default();
    llm.push([Step::Reply(vec![text("Hello.")])]);
    let count = Arc::new(AtomicUsize::new(0));
    let counter = {
        let count = count.clone();
        let manifest = Manifest::new("counter").requires::<dyn UiRegistry>();
        plugin(manifest, move |ctx| {
            let count = count.clone();
            async move {
                let registry = ctx.require::<dyn UiRegistry>()?;
                let item = |n: usize| {
                    DataContribution::StatusItem(StatusItem {
                        text: format!("Count {n}"),
                        action: None,
                    })
                };
                let never = ctx.callback(|_: Action| async { Ok(None) });
                let shown = registry.add(&ctx, item(0), never)?;
                let changer = registry.clone();
                let on_action = ctx.callback(move |action: Action| {
                    assert!(action.session.is_some(), "the user looks at a session");
                    let n = count.fetch_add(1, Ordering::SeqCst) + 1;
                    let result = changer.update(&shown, item(n));
                    async move { result.map(|()| None).map_err(|e| e.to_string()) }
                });
                let command = Command {
                    title: "Count one more".into(),
                    shortcut: Some("secondary-shift-u".into()),
                    action: Action::new("count"),
                };
                registry.add(&ctx, DataContribution::Command(command), on_action)?;
                Ok(())
            }
        })
    };
    let export = "agent.service\", \"ui.feed";
    let mut server = rpc_server(dir, addr, export);
    server.push(Arc::new(contrib_core::ContribCore));
    server.push(counter);
    // `remote` has `ui-auth` too, which needs `AuthService`. It is not exported.
    let (of, for_app) = (dir.to_path_buf(), llm.clone());
    let app = test.wait(async move { app(&of, for_app, server).await });
    let proxy = test.wait(async move { Proxy::start(addr).await });

    let (runtime, plugins) = remote(&test, dir, proxy.addr);
    let runtime = test.wait(launch(runtime, plugins)).unwrap();
    for name in UI {
        assert_eq!(active(&runtime, name), PluginState::Active, "{name}");
    }
    test.screen.shows("Connected");
    test.screen.shows("Count 0");
    test.screen.write("Hi");
    test.screen.press("enter");
    test.screen.shows("Answer: Hello.");

    // Another client.
    let agent = app.agent.clone();
    llm.push([Step::Reply(vec![text("Other.")])]);
    test.wait(async move {
        let session = agent.create_session(common::opts(), key("other")).await;
        let input = common::input("From elsewhere");
        agent
            .prompt(session.unwrap(), input, key("p"))
            .await
            .unwrap();
    });
    test.screen.shows("From elsewhere");

    // A command of the server, by its shortcut.
    test.screen.press("secondary-shift-u");
    test.screen.shows("Count 1");
    assert_eq!(count.load(Ordering::SeqCst), 1);

    test.screen.write("half a sen");
    test.screen.shows("half a sen");
    proxy.cut();
    test.screen.shows("Reconnecting");
    assert!(test.screen.has("half a sen"));
    test.screen.write("tence");
    // A prompt that cannot arrive is not lost.
    test.screen.press("enter");
    test.screen.shows("was not sent");
    // The server goes on.
    let agent = app.agent.clone();
    llm.push([Step::Reply(vec![text("Other.")])]);
    test.wait(async move {
        let session = agent.create_session(common::opts(), key("third")).await;
        let input = common::input("During the cut");
        agent
            .prompt(session.unwrap(), input, key("q"))
            .await
            .unwrap();
    });
    proxy.restore();
    test.screen.shows("Connected");
    test.screen.shows("During the cut");
    assert!(test.screen.has("half a sentence"));
    assert!(test.screen.has("Answer: Hello."));
    assert!(test.screen.has("Count 1"));
    test.screen.press("secondary-shift-u");
    test.screen.shows("Count 2");
    llm.push([Step::Reply(vec![text("It arrived.")])]);
    test.screen.press("enter");
    test.screen.shows("Answer: It arrived.");
    assert!(test.screen.has("You: half a sentence"));

    test.wait(async move { runtime.shutdown().await });
    test.wait(app.stop());
}

/// `ui-auth` with a browser that signs in at `provider`.
fn ui_auth(provider: &Provider, dir: &Path) -> Arc<dyn Plugin> {
    let provider_ = provider.clone();
    let siwc = provider.siwc(dir).with_browser(move |url| {
        let fields = [("code", "c"), ("client_id", "issued")];
        provider_.browser(&url, &fields);
        async { Ok(()) }
    });
    Arc::new(UiAuth::new(siwc))
}

fn files_with(dir: &Path, text: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files_with(&path, text));
        } else if String::from_utf8_lossy(&std::fs::read(&path).unwrap()).contains(text) {
            found.push(path);
        }
    }
    found
}

fn without(plugins: Plugins, name: &str) -> Plugins {
    let mut plugins = plugins;
    plugins.retain(|plugin| plugin.manifest().name != name);
    plugins
}

#[test]
fn a_sign_in_on_both_kinds_of_client() {
    let dir = tempfile::tempdir().unwrap();
    let addr = free_addr();
    for is_remote in [false, true] {
        let mut test = Test::new(Screen::new());
        let provider = test.wait(Provider::start());
        let name = if is_remote { "client" } else { "desktop" };
        let own = dir.path().join(name);
        let data = Paths::under(&own.join("mh")).data;
        std::fs::create_dir_all(&data).unwrap();
        let server_dir = dir.path().join("server-data");
        std::fs::create_dir_all(&server_dir).unwrap();
        let server = is_remote.then(|| {
            let export = "agent.service\", \"auth.service";
            let mut server = rpc_server(dir.path(), addr, export);
            let siwc = provider.siwc(&server_dir);
            server.push(Arc::new(AuthSiwc::new(server_dir.clone(), siwc)));
            let of = dir.path().to_path_buf();
            test.wait(async move { app(&of, FakeLlm::default(), server).await })
        });
        let (runtime, plugins) = match is_remote {
            true => remote(&test, dir.path(), addr),
            false => test.plugins(&own, "desktop", &FakeLlm::default()),
        };
        // The same plugin for both.
        let mut plugins = without(plugins, "ui-auth");
        plugins.push(ui_auth(&provider, &data));
        let auth = Arc::new(Mutex::new(None));
        let cell = auth.clone();
        let manifest = Manifest::new("probe").requires::<dyn AuthService>();
        plugins.push(plugin(manifest, move |ctx| {
            let cell = cell.clone();
            async move {
                *cell.lock().unwrap() = Some(ctx.require::<dyn AuthService>()?);
                Ok(())
            }
        }));
        let runtime = test.wait(launch(runtime, plugins)).unwrap();
        let auth: Arc<dyn AuthService> = auth.lock().unwrap().take().unwrap();
        test.screen.press("secondary-shift-p");
        test.screen.write("sign in with");
        test.screen.press("enter");
        let account = test.wait(async move {
            loop {
                let status = auth.status(ProviderId::new("openai")).await.unwrap();
                match status {
                    Some(account) => return account,
                    None => tokio::time::sleep(Duration::from_millis(10)).await,
                }
            }
        });
        assert_eq!(account.email.as_deref(), Some("a@b"));
        let here = files_with(&own, "the-refresh-token").len();
        let there = files_with(&server_dir, "the-refresh-token").len();
        match is_remote {
            true => {
                assert_eq!((here, there), (0, 1));
                assert!(files_with(&own, "the-access-token").is_empty());
                // Only the name of this installation stays here.
                assert_eq!(files_with(&own, "issued").len(), 1);
            }
            false => assert_eq!((here, there), (1, 0)),
        }
        test.wait(async move { runtime.shutdown().await });
        if let Some(server) = server {
            test.wait(server.stop());
        }
    }
}

/// The same directory of a plugin works on the desktop and on a server.
#[test]
fn a_plugin_in_typescript_on_both_kinds_of_program() {
    const WORD_COUNT: &str = include_str!("../../../js/examples/word-count/index.ts");
    for is_remote in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let mut test = Test::new(Screen::new());
        let llm = FakeLlm::default();
        llm.push([
            Step::Reply(vec![
                call("1", "word_count", json!({ "text": "one two three" })),
                call("2", "word_count", json!({ "text": "x".repeat(100_001) })),
            ]),
            Step::Reply(vec![text("Counted.")]),
        ]);
        let agent = if is_remote { "server" } else { "." };
        let config = Paths::under(&dir.join(agent).join("mh")).config;
        let plugin = config.join("plugins/word-count");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(plugin.join("index.ts"), WORD_COUNT).unwrap();

        let mut running = Vec::new();
        if is_remote {
            let addr = free_addr();
            let block = format!("[plugin.rpc-server]\nbind = \"{addr}\"\n");
            let profile = format!("[profile]\nextends = \"server\"\n{block}");
            std::fs::write(config.join("server.toml"), profile).unwrap();
            std::fs::write(config.join("token"), format!("{TOKEN}\n")).unwrap();
            let (runtime, plugins) = test.plugins(&dir.join(agent), "server", &llm);
            running.push(test.wait(launch(runtime, plugins)).unwrap());
            let (runtime, plugins) = remote(&test, dir, addr);
            running.push(test.wait(launch(runtime, plugins)).unwrap());
            test.screen.shows("Connected");
        } else {
            let (runtime, plugins) = test.plugins(dir, "desktop", &llm);
            running.push(test.wait(launch(runtime, plugins)).unwrap());
        }
        test.screen.shows("New session");
        test.screen.write("Count");
        test.screen.press("enter");
        test.screen.shows("Answer: Counted.");
        let results = llm.last_request().messages;
        let results: Vec<_> = results
            .iter()
            .filter_map(|message| match message {
                contract_llm::Message::ToolResult { content, .. } => Some(content.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(results[0], "3");
        assert!(results[1].contains("the text is too long"), "{results:?}");

        test.screen.shows("3 words");
        test.screen.press("secondary-shift-p");
        test.screen
            .until("commands", |screen| screen.has("Run a command"));
        test.screen.write("forget the counted");
        test.screen.press("enter");
        test.screen.shows("0 words");
        for runtime in running.into_iter().rev() {
            test.wait(async move { runtime.shutdown().await });
        }
    }
}
