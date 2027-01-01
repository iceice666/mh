//! The long-lived host owns profile watching. Changes to a plugin's effective
//! settings replace that instance, leaving unrelated scopes and services intact.
use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use mh_core::{Plugin, Runtime};
use mh_profile::{Document, Profiles};
use notify::{RecursiveMode, Watcher};
use tokio::sync::watch;

use crate::plugins::{BUILT_IN_PROFILES, Host, Table, build};
use crate::run::{Launch, all};

const DEBOUNCE: Duration = Duration::from_millis(300);
type Plugins = Vec<Arc<dyn Plugin>>;
type Settings = BTreeMap<String, toml::Value>;

fn profiles(launch: &Launch) -> Profiles {
    Profiles {
        builtin: BUILT_IN_PROFILES,
        dir: launch.paths.config.clone(),
    }
}

#[cfg(feature = "gui")]
pub(crate) fn with_editor(
    launch: &Launch,
    mut host: Host,
    status: watch::Receiver<String>,
) -> Host {
    let files = profiles(launch);
    let name = launch.profile.clone();
    let table = launch.table.clone();
    // A validation host must not retain the running window's runtime or publish
    // services. Only constructors and manifest checks run here.
    let mut validation = host.clone();
    validation.runtime = Runtime::new();
    validation.validating = true;
    validation.keep = Arc::default();
    host.editor = Some(ui_shell::ProfileEditor {
        profiles: files.clone(),
        name: name.clone(),
        known: table.names(),
        status,
        save: Arc::new(move |original, text| {
            if original.name != name || original.readonly {
                return Err("This profile cannot be modified".into());
            }
            let profile = files.parse(&name, text).map_err(|e| e.to_string())?;
            let plugins =
                build(&table, &profile, &validation, |_| true).map_err(|e| all(e).to_string())?;
            Runtime::validate_plugins(&plugins).map_err(|e| e.to_string())?;
            files.save(original, text).map_err(|e| e.to_string())
        }),
    });
    host
}

struct Pending {
    plugins: Plugins,
    settings: Settings,
    affected: BTreeSet<&'static str>,
}

pub(crate) struct Reload {
    pending: Option<Pending>,
    pub host: Host,
    pub plugins: Plugins,
    files: Profiles,
    table: Table,
    seen: Document,
    unreadable: bool,
    settings: Settings,
    status: watch::Sender<String>,
}

impl Reload {
    pub fn prepare(launch: &Launch) -> Result<Self> {
        let files = profiles(launch);
        let seen = files.document(&launch.profile)?;
        let profile = files.parse(&seen.name, &seen.text)?;
        let status = watch::Sender::new("Applied".to_owned());
        let host = launch.host()?;
        #[cfg(feature = "gui")]
        let host = with_editor(launch, host, status.subscribe());
        let plugins = build(&launch.table, &profile, &host, |_| true).map_err(all)?;
        let settings = profile.settings(&launch.table.names()).map_err(all)?;
        Ok(Self {
            pending: None,
            host,
            plugins,
            files,
            table: launch.table.clone(),
            seen,
            unreadable: false,
            settings,
            status,
        })
    }

    pub async fn watch(&mut self) {
        let (send, mut changed) = watch::channel(());
        let path = self.seen.path.clone();
        // Watch the directory: renames and Home Manager activations change the
        // directory entry. Periodic reconciliation covers lost events and links.
        let notify = send.clone();
        let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            if event.is_err()
                || event.is_ok_and(|e| {
                    !e.kind.is_access() && (e.paths.is_empty() || e.paths.contains(&path))
                })
            {
                notify.send_replace(());
            }
        })
        .and_then(|mut watcher| {
            watcher.watch(&self.files.dir, RecursiveMode::NonRecursive)?;
            Ok(watcher)
        });
        if watcher.is_err() {
            tracing::warn!("profile watcher unavailable, using polling");
        }
        loop {
            if let Err(error) = self.check().await {
                self.pending = None;
                // Diagnostics can include input values. Keep them local to the editor.
                tracing::warn!("profile reload failed");
                self.status.send_replace(format!("Reload failed — {error}"));
            }
            let delay = if self.pending.is_some() {
                DEBOUNCE
            } else {
                Duration::from_secs(3)
            };
            if tokio::time::timeout(delay, changed.changed()).await.is_ok() {
                while tokio::time::timeout(DEBOUNCE, changed.changed())
                    .await
                    .is_ok()
                {}
            }
        }
    }

    async fn check(&mut self) -> Result<()> {
        let document = self
            .files
            .document(&self.seen.name)
            .inspect_err(|_| self.unreadable = true)?;
        if !std::mem::take(&mut self.unreadable) && document == self.seen {
            // A long-running job must not make us rebuild all plugins every 300 ms.
            if let Some(pending) = self.pending.take() {
                self.apply(pending).await?;
            }
            return Ok(());
        }
        self.pending = None;
        self.seen = document;
        let profile = self.files.parse(&self.seen.name, &self.seen.text)?;
        let settings = profile.settings(&self.table.names()).map_err(all)?;
        let mut host = self.host.clone();
        // host-admin gets a new command list and protected set for the new graph.
        host.keep = Arc::default();
        let mut next = build(&self.table, &profile, &host, |_| true).map_err(all)?;
        Runtime::validate_plugins(&next)?;
        let mut changed = BTreeSet::new();
        for candidate in &mut next {
            let name = candidate.manifest().name;
            if let Some(old) = find(&self.plugins, name) {
                if self.settings.get(name) == settings.get(name) {
                    if name != "host-admin" {
                        *candidate = old.clone();
                    }
                    continue;
                }
                // These two updates need no service replacement. A new auth
                // dependency, however, needs a normal graph transaction.
                if live_update(old, candidate) {
                    self.settings.insert(name.into(), settings[name].clone());
                    *candidate = old.clone();
                    continue;
                }
            }
            changed.insert(name);
        }
        for plugin in &self.plugins {
            let name = plugin.manifest().name;
            if !settings.contains_key(name) {
                changed.insert(name);
            }
        }
        if changed.is_empty() {
            self.status.send_replace("Applied".into());
            return Ok(());
        }
        let affected = dependents(&self.plugins, changed);
        let restart: Vec<_> = ["ui-shell", "rpc-client", "rpc-server"]
            .into_iter()
            .filter(|n| affected.contains(n))
            .collect();
        if !restart.is_empty() {
            tracing::info!(?restart, "profile change requires restart");
            self.status
                .send_replace(format!("Restart required — {}", restart.join(", ")));
            return Ok(());
        }
        let pending = Pending {
            plugins: next,
            settings,
            affected,
        };
        self.apply(pending).await?;
        if self.pending.is_some() {
            self.status
                .send_replace("Pending — waiting for active work".into());
        }
        Ok(())
    }

    async fn apply(&mut self, pending: Pending) -> Result<()> {
        let Some(_leases) = idle(&self.plugins, &pending.affected) else {
            self.pending = Some(pending);
            return Ok(());
        };
        self.status.send_replace("Reloading".into());
        self.host
            .runtime
            .reconfigure(pending.plugins.clone())
            .await?;
        self.plugins = pending.plugins;
        self.settings = pending.settings;
        self.status.send_replace("Applied".into());
        tracing::info!("profile reloaded");
        Ok(())
    }
}

fn find<'a>(plugins: &'a Plugins, name: &str) -> Option<&'a Arc<dyn Plugin>> {
    plugins.iter().find(|p| p.manifest().name == name)
}

fn live_update(previous: &Arc<dyn Plugin>, next: &Arc<dyn Plugin>) -> bool {
    let old = previous.as_ref() as &dyn Any;
    let new = next.as_ref() as &dyn Any;
    if let (Some(old), Some(new)) = (old.downcast_ref::<llm_core::LlmCore>(), new.downcast_ref()) {
        return old.update_models(new);
    }
    if let (Some(old), Some(new)) = (
        old.downcast_ref::<agent_default::AgentDefault>(),
        new.downcast_ref(),
    ) {
        old.update_model(new);
        return true;
    }
    false
}

fn dependents(plugins: &Plugins, mut affected: BTreeSet<&'static str>) -> BTreeSet<&'static str> {
    let manifests: Vec<_> = plugins.iter().map(|p| p.manifest()).collect();
    loop {
        let before = affected.len();
        for plugin in &manifests {
            if manifests.iter().any(|provider| {
                affected.contains(provider.name)
                    && provider
                        .provides
                        .iter()
                        .any(|key| plugin.requires.contains(key))
            }) {
                affected.insert(plugin.name);
            }
        }
        if affected.len() == before {
            return affected;
        }
    }
}

fn idle(
    plugins: &Plugins,
    affected: &BTreeSet<&str>,
) -> Option<Vec<tokio::sync::OwnedRwLockWriteGuard<()>>> {
    let mut leases = Vec::new();
    for plugin in plugins {
        let any = plugin.as_ref() as &dyn Any;
        if let Some(agent) = any.downcast_ref::<agent_default::AgentDefault>()
            && affected
                .iter()
                .any(|name| !name.starts_with("ui-") && *name != "terminal-pty")
        {
            leases.push(agent.idle()?);
        }
        if affected.contains(plugin.manifest().name) {
            if let Some(shell) = any.downcast_ref::<tool_shell::ToolShell>() {
                leases.push(shell.idle()?);
            }
            if let Some(terminal) = any.downcast_ref::<terminal_pty::TerminalPty>() {
                leases.push(terminal.idle()?);
            }
        }
    }
    Some(leases)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::OnceLock;

    use contract_llm::Llm;
    use mh_core::{Context, Manifest, async_trait};
    use mh_profile::Paths;

    struct Observe(Arc<OnceLock<Arc<dyn Llm>>>);

    #[async_trait]
    impl Plugin for Observe {
        fn manifest(&self) -> Manifest {
            Manifest::new("observe").requires::<dyn Llm>()
        }
        async fn apply(&self, ctx: Context) -> Result<()> {
            self.0
                .set(ctx.require::<dyn Llm>()?)
                .map_err(|_| anyhow::anyhow!("consumer restarted"))?;
            Ok(())
        }
    }

    fn setup(text: &str) -> (tempfile::TempDir, Launch) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::under(dir.path());
        paths.create().unwrap();
        fs::write(paths.config.join("test.toml"), text).unwrap();
        (dir, Launch::new(paths, "test".into()))
    }

    #[tokio::test]
    async fn changes_models_without_restarting_consumers() {
        let text = "[profile]\nplugins=['llm-core','observe']\n[plugin.llm-core]\nproviders=['openai']\ndefault_model='openai/one'\n";
        let (_dir, mut launch) = setup(text);
        let observer = Arc::new(OnceLock::new());
        let capture = observer.clone();
        launch
            .table
            .add("observe", move |_| Observe(capture.clone()));
        let mut reload = Reload::prepare(&launch).unwrap();
        let rt = crate::launch(reload.host.runtime.clone(), reload.plugins.clone())
            .await
            .unwrap();
        let current = || observer.get().unwrap().default_model().unwrap().model;
        assert_eq!(current(), "one");
        fs::write(&reload.seen.path, text.replace("one", "two")).unwrap();
        reload.check().await.unwrap();
        assert_eq!(current(), "two");
        fs::write(
            &reload.seen.path,
            text.replace("one", "three").replace("'llm-core',", ""),
        )
        .unwrap();
        assert!(reload.check().await.is_err());
        assert_eq!(current(), "two");
        rt.shutdown().await;
    }

    #[tokio::test]
    async fn protected_service_changes_require_restart() {
        let (_dir, launch) = setup("[profile]\nplugins=['contrib-core']");
        let mut reload = Reload::prepare(&launch).unwrap();
        let rt = crate::launch(reload.host.runtime.clone(), reload.plugins.clone())
            .await
            .unwrap();
        fs::write(&reload.seen.path,"[profile]\nplugins=['contrib-core','rpc-server']\n[plugin.rpc-server]\nexport=['ui.feed']").unwrap();
        reload.check().await.unwrap();
        assert!(reload.status.borrow().starts_with("Restart required"));
        assert_eq!(rt.status().len(), 1);
        rt.shutdown().await;
    }

    #[tokio::test]
    async fn watches_replacements_and_recovers_after_an_invalid_edit() {
        let (dir, launch) = setup("[profile]\nplugins=['contrib-core','host-admin']");
        let mut reload = Reload::prepare(&launch).unwrap();
        let rt = crate::launch(reload.host.runtime.clone(), reload.plugins.clone())
            .await
            .unwrap();
        let path = reload.seen.path.clone();
        let mut status = reload.status.subscribe();
        let watcher = tokio::spawn(async move { reload.watch().await });
        fs::write(&path, "[").unwrap();
        let wait = |mut rx: watch::Receiver<String>, prefix: &'static str| async move {
            tokio::time::timeout(
                Duration::from_secs(8),
                rx.wait_for(|s| s.starts_with(prefix)),
            )
            .await
            .unwrap()
            .unwrap();
        };
        wait(status.clone(), "Reload failed").await;
        assert_eq!(rt.status().len(), 2);
        let target = dir.path().join("generation");
        fs::write(
            &target,
            "[profile]\nplugins=['contrib-core','host-admin','terminal-pty']",
        )
        .unwrap();
        let replacement = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &replacement).unwrap();
        fs::rename(&replacement, &path).unwrap();
        wait(status.clone(), "Applied").await;
        assert_eq!(rt.status().len(), 3);
        status.borrow_and_update();
        fs::write(
            &replacement,
            "[profile]\nplugins=['contrib-core','host-admin']",
        )
        .unwrap();
        fs::rename(&replacement, &path).unwrap();
        tokio::time::timeout(Duration::from_secs(8), status.changed())
            .await
            .unwrap()
            .unwrap();
        wait(status, "Applied").await;
        assert_eq!(rt.status().len(), 2);
        watcher.abort();
        rt.shutdown().await;
    }
}
