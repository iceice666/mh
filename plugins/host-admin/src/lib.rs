//! A command for each plugin that stops it or starts it again.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use contract_ui::{Action, ActionResult, Command, ContributionId, DataContribution, UiRegistry};
use mh_core::{Context, Manifest, Plugin, PluginState, PluginStatus, Runtime, async_trait};

const NAME: &str = "host-admin";

pub struct HostAdmin {
    runtime: Runtime,
    keep: Arc<OnceLock<BTreeSet<String>>>,
}

impl HostAdmin {
    /// `keep` has the plugins without a command: when they were stopped, there would be
    /// no place left to start them again. The host sets it before the runtime starts,
    /// because only then it knows all plugins.
    pub fn new(runtime: Runtime, keep: Arc<OnceLock<BTreeSet<String>>>) -> Self {
        Self { runtime, keep }
    }
}

struct Admin {
    runtime: Runtime,
    registry: Arc<dyn UiRegistry>,
    commands: OnceLock<BTreeMap<String, ContributionId>>,
}

#[async_trait]
impl Plugin for HostAdmin {
    fn manifest(&self) -> Manifest {
        Manifest::new(NAME).requires::<dyn UiRegistry>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let admin = Arc::new(Admin {
            runtime: self.runtime.clone(),
            registry: ctx.require::<dyn UiRegistry>()?,
            commands: OnceLock::new(),
        });
        let on_action = {
            let admin = admin.clone();
            ctx.callback(move |action: Action| {
                let admin = admin.clone();
                async move { admin.switch(&action.id).await }
            })
        };
        let none = BTreeSet::new();
        let keep = self.keep.get().unwrap_or(&none);
        let mut commands = BTreeMap::new();
        for plugin in admin.runtime.status() {
            if plugin.name != NAME && !keep.contains(&plugin.name) {
                let item = command(&plugin);
                let id = admin.registry.add(&ctx, item, on_action.clone())?;
                commands.insert(plugin.name, id);
            }
        }
        let _ = admin.commands.set(commands);
        Ok(())
    }
}

fn is_off(plugin: &PluginStatus) -> bool {
    matches!(plugin.state, PluginState::Disabled | PluginState::Failed)
}

fn command(plugin: &PluginStatus) -> DataContribution {
    let name = &plugin.name;
    let verb = if is_off(plugin) { "Start" } else { "Stop" };
    DataContribution::Command(Command {
        name: None,
        title: format!("{verb} the plugin {name}"),
        shortcut: None,
        action: Action::new(name),
    })
}

impl Admin {
    async fn switch(&self, name: &str) -> ActionResult {
        let state = || {
            let mut plugins = self.runtime.status().into_iter();
            plugins.find(|plugin| plugin.name == name)
        };
        let before = state().ok_or_else(|| format!("there is no plugin `{name}`"))?;
        let result = match is_off(&before) {
            true => self.runtime.enable(name).await,
            false => self.runtime.disable(name).await,
        };
        // The others can have changed too, but whether they are off does not depend on
        // this one.
        for plugin in self.runtime.status() {
            if let Some(id) = self.commands.get().and_then(|all| all.get(&plugin.name)) {
                let _ = self.registry.update(id, command(&plugin));
            }
        }
        if let Err(error) = result {
            tracing::error!(plugin = name, %error, "cannot switch a plugin");
            return Err(error.to_string());
        }
        match state() {
            Some(PluginStatus {
                error: Some(error), ..
            }) => Err(error),
            Some(plugin) if plugin.state == PluginState::Pending => {
                let services = plugin.waiting_for.iter().map(ToString::to_string);
                let services = services.collect::<Vec<_>>().join(", ");
                Ok(Some(format!("The plugin {name} waits for {services}")))
            }
            _ => Ok(None),
        }
    }
}
