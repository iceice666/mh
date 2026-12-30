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
