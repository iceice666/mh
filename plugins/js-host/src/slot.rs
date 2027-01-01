//! Loads a plugin again when its files change.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::Context as _;
use notify::{RecursiveMode, Watcher};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot, watch};

use crate::plugin::{Loaded, Log, Running};
use crate::source::{self, Source};
use crate::{Permissions, Shared};

/// An editor often writes a file in several steps.
const DEBOUNCE: Duration = Duration::from_millis(300);

/// One directory in `plugins`, or a draft that can become that directory.
struct Slot {
    shared: Arc<Shared>,
    dir: PathBuf,
    /// The name of the directory.
    name: String,
    /// What was found the last time, also when it did not work.
    seen: Option<Result<Source, String>>,
    running: Option<(Running, Source)>,
    /// Kept even when a limit stops the engine, for inspection or another edit.
    draft: Option<Source>,
    log: Log,
}

/// Loads all plugins, then watches the directory.
pub async fn start(shared: Arc<Shared>, dir: PathBuf) -> anyhow::Result<()> {
    let slots = Arc::new(Slots {
        shared: shared.clone(),
        dir: dir.clone(),
        handles: Mutex::default(),
    });
    crate::creative::register(&shared, slots.clone())?;
    if let Err(error) = fs::create_dir_all(&dir) {
        tracing::warn!(dir = %dir.display(), %error, "there are no JS plugins");
        return Ok(());
    }
    let (change, changes) = watch::channel(());
    // Before the first look, so that no change is missed.
    let mut files = match Files::watch(&dir, change) {
        Ok(files) => Some(files),
        Err(error) => {
            tracing::warn!(%error, "JS plugins will not be loaded again when they change");
            None
        }
    };
    let names = names(&dir).with_context(|| format!("cannot read {}", dir.display()))?;
    // One after the other, so that the same plugin wins every time when two of them
    // register the same name.
    for name in names {
        if let Some(files) = &mut files {
            files.follow_link(&dir.join(&name));
        }
        slots.request(&name, Command::Refresh).await?;
    }
    if let Some(files) = files {
        let stopped = shared.ctx.cancel_token();
        shared.ctx.clone().spawn(async move {
            tokio::select! {
                () = stopped.cancelled() => {}
                () = follow(&slots, files, changes) => {}
            }
        })?;
    }
    Ok(())
}

/// Watches the files of all plugins.
struct Files {
    watcher: notify::RecommendedWatcher,
    /// Where links in the directory lead to. The watcher does not follow them itself.
    links: BTreeSet<PathBuf>,
}

impl Files {
    fn watch(dir: &Path, change: watch::Sender<()>) -> notify::Result<Self> {
        let changed = move |event: notify::Result<notify::Event>| {
            // Our own reading is an event on Linux.
            if !event.is_ok_and(|event| event.kind.is_access()) {
                change.send_replace(());
            }
        };
        let mut watcher = notify::recommended_watcher(changed)?;
        watcher.watch(dir, RecursiveMode::Recursive)?;
        Ok(Self {
            watcher,
            links: BTreeSet::new(),
        })
    }

    /// Also watches the directory of a plugin that is a link.
    fn follow_link(&mut self, dir: &Path) {
        if !dir.is_symlink() {
            return;
        }
        let Ok(target) = fs::canonicalize(dir) else {
            return;
        };
        if self.links.contains(&target) {
            return;
        }
        match self.watcher.watch(&target, RecursiveMode::Recursive) {
            Ok(()) => drop(self.links.insert(target)),
            Err(error) => tracing::warn!(
                dir = %target.display(), %error,
                "a JS plugin will not be loaded again when it changes"
            ),
        }
    }
}

/// The directories of the plugins, sorted.
fn names(dir: &Path) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        // Through a link too: some people keep their config elsewhere.
        if entry.path().is_dir() && !name.starts_with('.') && name != "node_modules" {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

pub enum Command {
    Refresh,
    Info,
    Read,
    Logs,
    Load {
        entry: &'static str,
        code: String,
        permissions: Permissions,
    },
    Save(String),
    Unload(String),
}

type Request = (Command, oneshot::Sender<anyhow::Result<Value>>);

struct Handle {
    change: watch::Sender<()>,
    requests: mpsc::Sender<Request>,
}

pub struct Slots {
    shared: Arc<Shared>,
    dir: PathBuf,
    handles: Mutex<BTreeMap<String, Handle>>,
}

impl Slots {
    fn open(&self, name: &str, create: bool) -> anyhow::Result<mpsc::Sender<Request>> {
        let mut handles = self.handles.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(handle) = handles.get(name) {
            return Ok(handle.requests.clone());
        }
        anyhow::ensure!(create, "no such plugin: {name}");
        let slot = Slot {
            shared: self.shared.clone(),
            dir: self.dir.join(name),
            name: name.into(),
            seen: None,
            running: None,
            draft: None,
            log: Log::default(),
        };
        let (change, changes) = watch::channel(());
        let (requests, receive) = mpsc::channel(8);
        let stopped = self.shared.ctx.cancel_token();
        self.shared.ctx.spawn(async move {
            tokio::select! {
                () = stopped.cancelled() => {}
                () = slot.run(changes, receive) => {}
            }
        })?;
        handles.insert(
            name.into(),
            Handle {
                change,
                requests: requests.clone(),
            },
        );
        Ok(requests)
    }

    pub async fn request(&self, name: &str, cmd: Command) -> anyhow::Result<Value> {
        let requests = self.open(name, matches!(cmd, Command::Refresh | Command::Load { .. }))?;
        let (send, result) = oneshot::channel();
        requests
            .send((cmd, send))
            .await
            .map_err(|_| anyhow::anyhow!("js-host stopped"))?;
        result.await?
    }

    pub fn permissions(&self, name: &str) -> Value {
        let policy = &self.shared.policy;
        json!({"draft":policy.ceiling(name, true), "installed":policy.ceiling(name, false)})
    }

    pub async fn list(&self) -> anyhow::Result<Value> {
        let names: Vec<_> = self
            .handles
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .keys()
            .cloned()
            .collect();
        let mut plugins = Vec::new();
        for name in names {
            let info = self.request(&name, Command::Info).await?;
            if !info.is_null() {
                plugins.push(info);
            }
        }
        Ok(Value::Array(plugins))
    }
}

/// Tells all plugins about every change. Each finds out itself whether it is new.
async fn follow(slots: &Slots, mut files: Files, mut changes: watch::Receiver<()>) {
    while changes.changed().await.is_ok() {
        tokio::time::sleep(DEBOUNCE).await;
        changes.mark_unchanged();
        for name in names(&slots.dir).unwrap_or_default() {
            files.follow_link(&slots.dir.join(&name));
            if slots.open(&name, true).is_err() {
                return;
            }
        }
        for slot in slots
            .handles
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
        {
            slot.change.send_replace(());
        }
    }
}

impl Slot {
    async fn run(
        mut self,
        mut changes: watch::Receiver<()>,
        mut requests: mpsc::Receiver<Request>,
    ) {
        loop {
            let stopped = async {
                match &self.running {
                    Some((running, _)) => running.stopped().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                Ok(()) = changes.changed() => self.update().await,
                reason = stopped => self.abort(reason).await,
                request = requests.recv() => {
                    let Some((cmd, send)) = request else { return };
                    if !send.is_closed() {
                        let result = self.command(cmd).await;
                        if let Err(error) = &result {
                            self.log.push(&format!("Error: {error}"));
                        }
                        let _ = send.send(result);
                    }
                }
            }
        }
    }

    fn info(&self) -> Value {
        if self.draft.is_none() && self.seen.is_none() {
            return Value::Null;
        }
        json!({
            "name": self.name,
            "temporary": self.draft.is_some(),
            "running": self.running.is_some(),
            "revision": self.draft.as_ref().map(Source::revision),
            "permissions": self.running.as_ref().map(|(running, _)| running.permissions.as_ref()),
        })
    }

    fn draft(&self, revision: &str) -> anyhow::Result<&Source> {
        let source = self.draft.as_ref().context("not a temporary plugin")?;
        anyhow::ensure!(
            source.revision() == revision,
            "the revision changed; read the plugin again"
        );
        Ok(source)
    }

    async fn command(&mut self, cmd: Command) -> anyhow::Result<Value> {
        match cmd {
            Command::Refresh => self.update().await,
            Command::Info => (),
            Command::Logs => return Ok(self.log.read()),
            Command::Read => {
                let source = self
                    .draft
                    .as_ref()
                    .or_else(|| self.running.as_ref().map(|(_, source)| source))
                    .context("no loaded source")?;
                let mut info = self.info();
                info["entry"] = json!(source.entry);
                info["code"] = json!(source.original.as_ref());
                return Ok(info);
            }
            Command::Load {
                entry,
                code,
                permissions,
            } => {
                anyhow::ensure!(
                    self.seen.is_none() && !self.dir.try_exists()? && !self.dir.is_symlink(),
                    "a plugin directory already exists"
                );
                let source = tokio::task::spawn_blocking(move || Source::memory(entry, code))
                    .await?
                    .map_err(anyhow::Error::msg)?;
                self.replace(source.clone(), Some(&permissions))
                    .await
                    .map_err(anyhow::Error::msg)?;
                self.draft = Some(source);
            }
            Command::Save(revision) => {
                let source = self.draft(&revision)?.clone();
                anyhow::ensure!(
                    self.running.is_some(),
                    "reload the stopped plugin before saving"
                );
                let dir = self.dir.clone();
                tokio::task::spawn_blocking(move || source.install(&dir)).await??;
                // The watcher will see exactly this version; do not run apply twice.
                self.seen = self.draft.take().map(Ok);
                return Ok(json!({"installed": self.dir}));
            }
            Command::Unload(revision) => {
                self.draft(&revision)?;
                if let Some((running, _)) = self.running.take() {
                    running.dispose().await;
                }
                self.draft = None;
                // A directory may have appeared while the draft was active.
                self.update().await;
                return Ok(json!({"unloaded": self.name}));
            }
        }
        Ok(self.info())
    }

    async fn abort(&mut self, reason: js_engine::StopReason) {
        self.log.push(&format!("Stopped: {reason}"));
        tracing::warn!(
            plugin = %self.name,
            "a JS plugin was stopped: {reason}. It is loaded again when its files change"
        );
        if let Some((running, _)) = self.running.take() {
            running.dispose().await;
        }
    }

    /// Reads the files and changes to the new version, when there is one.
    async fn update(&mut self) {
        if self.draft.is_some() {
            return;
        }
        let dir = self.dir.clone();
        let found = tokio::task::spawn_blocking(move || source::read(&dir)).await;
        let found = match found.unwrap_or_else(|e| Err(e.to_string())) {
            Ok(Some(source)) => Ok(source),
            Ok(None) => {
                self.seen = None;
                if let Some((running, _)) = self.running.take() {
                    running.dispose().await;
                    tracing::info!(plugin = %self.name, "a JS plugin was removed");
                }
                return;
            }
            Err(error) => Err(error),
        };
        if self.seen.as_ref() == Some(&found) {
            return;
        }
        self.seen = Some(found.clone());
        let result = match found {
            Ok(source) => self.replace(source, None).await,
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            self.log.push(&format!("Error: {error}"));
            let kept = match self.running {
                Some(_) => ", so the earlier version stays",
                None => "",
            };
            tracing::warn!(plugin = %self.name, "a JS plugin cannot be loaded{kept}: {error}");
        }
    }

    async fn replace(&mut self, source: Source, draft: Option<&Permissions>) -> Result<(), String> {
        // The new version can still fail here without any harm.
        let loaded =
            Loaded::new(&self.shared, &self.name, &source, draft, self.log.clone()).await?;
        // Both versions would register the same names.
        let old = self.running.take();
        let old = match old {
            Some((running, source)) => {
                let previous = draft.map(|_| running.permissions.clone());
                running.dispose().await;
                Some((source, previous))
            }
            None => None,
        };
        let error = match loaded.apply(&self.shared).await {
            Ok(running) => {
                let what = if old.is_some() {
                    "loaded again"
                } else {
                    "loaded"
                };
                tracing::info!(plugin = %self.name, "a JS plugin was {what}");
                self.running = Some((running, source));
                return Ok(());
            }
            Err(error) => error,
        };
        if let Some((old, previous)) = old {
            let again = match Loaded::new(
                &self.shared,
                &self.name,
                &old,
                previous.as_deref(),
                self.log.clone(),
            )
            .await
            {
                Ok(loaded) => loaded.apply(&self.shared).await,
                Err(error) => Err(error),
            };
            match again {
                Ok(running) => self.running = Some((running, old)),
                Err(error) => tracing::warn!(
                    plugin = %self.name,
                    "the earlier version of a JS plugin does not start any more: {error}"
                ),
            }
        }
        Err(error)
    }
}
