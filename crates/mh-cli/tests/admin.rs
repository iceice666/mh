//! `host-admin`: plugins that are stopped and started by a command.

mod common;

use std::sync::{Arc, Mutex};

use common::{plugin, soon};
use contract_ui::{Action, Contribution, DataContribution, UiFeed};
use futures_util::StreamExt as _;
use mh_cli::{BUILT_IN_PROFILES, Host, Table, build, launch};
use mh_core::{Manifest, PluginState, Runtime};
use mh_profile::{Paths, Profiles};

fn title(contribution: &Contribution) -> &str {
    match &contribution.item {
        DataContribution::Command(command) => &command.title,
        other => panic!("{other:?}"),
    }
}

/// The plugins that can be stopped.
fn names(all: &[Contribution]) -> Vec<String> {
    let names = all.iter().map(|c| title(c).rsplit(' ').next().unwrap());
    names.map(str::to_string).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_is_stopped_and_started() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::under(dir.path());
    std::fs::create_dir_all(&paths.config).unwrap();
    let text = "[profile]\nextends = \"server\"\n[plugin.rpc-server]\nbind = \"127.0.0.1:0\"\n";
    std::fs::write(paths.config.join("server.toml"), text).unwrap();
    let profiles = Profiles {
        builtin: BUILT_IN_PROFILES,
        dir: paths.config.clone(),
    };
    let profile = profiles.read("server").unwrap();
    let host = Host::new(paths, "/".into(), Runtime::new());
    let mut plugins = build(&Table::built_in(), &profile, &host, |_| true).unwrap();
    let cell = Arc::new(Mutex::new(None));
    let feed = cell.clone();
    let manifest = Manifest::new("probe").requires::<dyn UiFeed>();
    plugins.push(plugin(manifest, move |ctx| {
        let cell = cell.clone();
        async move {
            *cell.lock().unwrap() = Some(ctx.require::<dyn UiFeed>()?);
            Ok(())
        }
    }));
    let runtime = launch(host.runtime.clone(), plugins).await.unwrap();
    let feed: Arc<dyn UiFeed> = feed.lock().unwrap().take().unwrap();
    let mut items = feed.subscribe().await.unwrap();
    let all = soon(items.next()).await.unwrap();
    // Everything that `rpc-server` needs is missing.
    let mut can_stop = names(&all);
    can_stop.sort();
    assert_eq!(
        can_stop,
        [
            "agent-instructions",
            "approval-default",
            "js-host",
            "llm-anthropic-messages",
            "llm-openai-chat",
            "llm-openai-responses",
            "probe",
            "ptc-quickjs",
            "tool-ask",
            "tool-fs",
            "tool-plan",
            "tool-shell",
            "tool-task",
            "tool-web",
            "workspace-direnv",
        ]
    );

    let shell = all.iter().find(|c| title(c).ends_with("tool-shell"));
    let id = shell.unwrap().id.clone();
    let switch = || feed.invoke(id.clone(), Action::new("tool-shell"));
    let state = || {
        let mut all = runtime.status().into_iter();
        all.find(|plugin| plugin.name == "tool-shell")
            .unwrap()
            .state
    };
    for (expected, verb) in [
        (PluginState::Disabled, "Start"),
        (PluginState::Active, "Stop"),
    ] {
        assert_eq!(switch().await, Ok(None));
        assert_eq!(state(), expected);
        let all = soon(items.next()).await.unwrap();
        let shell = all.iter().find(|c| c.id == id).unwrap();
        assert_eq!(title(shell), format!("{verb} the plugin tool-shell"));
    }
    drop((feed, items));
    runtime.shutdown().await;
}
