//! From a profile to running plugins.

mod common;

use std::path::PathBuf;
use std::sync::Arc;

use common::{FakeLlm, plugin};
use contract_llm::Llm;
use mh_cli::{BUILT_IN_PROFILES, Host, Table, build, launch};
use mh_core::{Context, Manifest, Plugin, Runtime, async_trait};
use mh_profile::{Paths, Profile, Profiles};

fn host(dir: &tempfile::TempDir) -> Host {
    let paths = Paths::under(dir.path());
    Host::new(paths, PathBuf::from("/"), Runtime::new())
}

fn read(host: &Host, name: &str, text: &str) -> Profile {
    std::fs::create_dir_all(&host.paths.config).unwrap();
    std::fs::write(host.paths.config.join(format!("{name}.toml")), text).unwrap();
    let profiles = Profiles {
        builtin: BUILT_IN_PROFILES,
        dir: host.paths.config.clone(),
    };
    profiles.read(name).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_built_in_profiles_start() {
    for (name, _) in BUILT_IN_PROFILES {
        let dir = tempfile::tempdir().unwrap();
        let host = host(&dir);
        // The port of the profile can be in use on this machine, and no server is there.
        let block = match *name {
            "server" => "[plugin.rpc-server]\nbind = \"127.0.0.1:0\"\n",
            "remote" => "[plugin.rpc-client]\nurl = \"ws://127.0.0.1:1\"\n",
            _ => "",
        };
        let text = format!("[profile]\nextends = \"{name}\"\n{block}");
        let profile = read(&host, name, &text);
        std::fs::write(host.paths.config.join("token"), "t").unwrap();
        // The window is in `gui.rs`.
        let wanted = |name: &str| !name.starts_with("ui-");
        let plugins = build(&Table::built_in(), &profile, &host, wanted).unwrap();
        launch(host.runtime.clone(), plugins)
            .await
            .unwrap()
            .shutdown()
            .await;
    }
}

struct Named(FakeLlm);

#[async_trait]
impl Plugin for Named {
    fn manifest(&self) -> Manifest {
        Manifest::new("other-llm").provides::<dyn Llm>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        ctx.provide::<dyn Llm>(Arc::new(self.0.clone()))?;
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_plugins_for_one_service() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(&dir);
    let mut table = Table::built_in();
    table.add("other-llm", |_| Named(FakeLlm::default()));

    let both =
        "[profile]\nextends = \"server\"\nadd = [\"other-llm\"]\nremove = [\"rpc-server\"]\n";
    let plugins = build(&table, &read(&host, "both", both), &host, |_| true).unwrap();
    let error = launch(host.runtime.clone(), plugins)
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(
        error.contains("other-llm") && error.contains("llm-core"),
        "{error}"
    );

    // One takes the place of the other.
    let host = self::host(&dir);
    let swap = "[profile]\nextends = \"server\"\nadd = [\"other-llm\"]\n\
                remove = [\"rpc-server\", \"llm-core\", \"llm-openai-chat\", \"llm-openai-responses\", \
                \"llm-anthropic-messages\"]\n";
    let plugins = build(&table, &read(&host, "swap", swap), &host, |_| true).unwrap();
    launch(host.runtime.clone(), plugins)
        .await
        .unwrap()
        .shutdown()
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_that_waits_is_an_error() {
    let waits = plugin(Manifest::new("waits").requires::<dyn Llm>(), |_| async {
        Ok(())
    });
    let error = launch(Runtime::new(), vec![waits])
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(
        error.contains("`waits` waits for") && error.contains("Llm"),
        "{error}"
    );
}

#[test]
fn settings_for_a_plugin_without_settings() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(&dir);
    let text = "[profile]\nextends = \"server\"\n[plugin.tool-fs]\nx = 1\n";
    let errors = build(&Table::built_in(), &read(&host, "x", text), &host, |_| true);
    let errors = errors.err().unwrap();
    assert_eq!((errors.len(), errors[0].line), (1, 4));
}

#[tokio::test(flavor = "multi_thread")]
async fn hot_reload_waits_for_the_whole_turn_queue() {
    use common::{FnPlugin, Step, input, key, opts, soon};
    use contract_agent::{AgentService, WhenBusy};
    use tokio::sync::mpsc;

    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::under(dir.path());
    paths.create().unwrap();
    let file = paths.config.join("busy.toml");
    let base =
        "[profile]\nplugins=['session-sqlite','tools-core','fake-llm','agent-default','observe']";
    std::fs::write(&file, base).unwrap();
    let mut app = mh_cli::Launch::new(paths, "busy".into());
    let llm = FakeLlm::default();
    let (first, a) = mpsc::unbounded_channel();
    let (second, b) = mpsc::unbounded_channel();
    llm.push([Step::Slow(a), Step::Slow(b)]);
    let fake = llm.clone();
    app.table.add("fake-llm", move |_| fake.clone());
    let (ready, mut agent) = mpsc::unbounded_channel();
    app.table.add("observe", move |_| {
        let ready = ready.clone();
        FnPlugin {
            manifest: Manifest::new("observe").requires::<dyn AgentService>(),
            apply: move |ctx: Context| {
                let ready = ready.clone();
                async move {
                    ready.send(ctx.require::<dyn AgentService>()?).unwrap();
                    Ok(())
                }
            },
        }
    });
    let (added, mut changes) = mpsc::unbounded_channel();
    app.table.add("extra", move |_| {
        let added = added.clone();
        FnPlugin {
            manifest: Manifest::new("extra"),
            apply: move |_: Context| {
                added.send(()).unwrap();
                async { Ok(()) }
            },
        }
    });
    let (close, closed) = mpsc::unbounded_channel();
    let serving = tokio::spawn(mh_cli::serve(app, Some(closed)));
    let agent = soon(agent.recv()).await.unwrap();
    let session = agent.create_session(opts(), key("session")).await.unwrap();
    for message in ["first", "second"] {
        agent
            .prompt(
                session.clone(),
                input(message),
                key(message),
                WhenBusy::Queue,
            )
            .await
            .unwrap();
    }
    std::fs::write(&file, base.replace("'observe'", "'observe','extra'")).unwrap();
    let pending = || changes.is_empty();
    tokio::time::sleep(std::time::Duration::from_millis(650)).await;
    assert!(pending());
    first.send("first done".to_string()).unwrap();
    drop(first);
    soon(async {
        while llm.requests.lock().unwrap().len() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert!(pending());
    second.send("second done".to_string()).unwrap();
    drop(second);
    soon(changes.recv()).await.unwrap();
    close.send(()).unwrap();
    assert_eq!(soon(serving).await.unwrap().unwrap(), 0);
}
