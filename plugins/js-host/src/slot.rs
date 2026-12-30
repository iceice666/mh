//! Loads a plugin again when its files change.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use notify::{RecursiveMode, Watcher};
use tokio::sync::watch;

use crate::Shared;
use crate::plugin::{Loaded, Running};
use crate::source::{self, Source};

/// An editor often writes a file in several steps.
const DEBOUNCE: Duration = Duration::from_millis(300);

/// One directory in `plugins`.
struct Slot {
    shared: Arc<Shared>,
    dir: PathBuf,
    /// The name of the directory.
    name: String,
    /// What was found the last time, also when it did not work.
    seen: Option<Result<Source, String>>,
    running: Option<(Running, Source)>,
}

/// Loads all plugins, then watches the directory.
pub async fn start(shared: Arc<Shared>, dir: PathBuf) -> anyhow::Result<()> {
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
    let mut slots = BTreeMap::new();
    let names = names(&dir).with_context(|| format!("cannot read {}", dir.display()))?;
    // One after the other, so that the same plugin wins every time when two of them
    // register the same name.
    for name in names {
        if let Some(files) = &mut files {
            files.follow_link(&dir.join(&name));
        }
        add(&shared, &dir, name, &mut slots).await?;
    }
    if let Some(files) = files {
        let stopped = shared.ctx.cancel_token();
        shared.ctx.clone().spawn(async move {
            tokio::select! {
                () = stopped.cancelled() => {}
                () = follow(&shared, &dir, slots, files, changes) => {}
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

type Slots = BTreeMap<String, watch::Sender<()>>;

async fn add(
    shared: &Arc<Shared>,
    dir: &Path,
    name: String,
    slots: &mut Slots,
) -> anyhow::Result<()> {
    let mut slot = Slot {
        shared: shared.clone(),
        dir: dir.join(&name),
        name: name.clone(),
        seen: None,
        running: None,
    };
    slot.update().await;
    let (change, changes) = watch::channel(());
    slots.insert(name, change);
    let stopped = shared.ctx.cancel_token();
    shared.ctx.spawn(async move {
        tokio::select! {
            () = stopped.cancelled() => {}
            () = slot.run(changes) => {}
        }
    })?;
    Ok(())
}

/// Tells all plugins about every change. Each finds out itself whether it is new.
async fn follow(
    shared: &Arc<Shared>,
    dir: &Path,
    mut slots: Slots,
    mut files: Files,
    mut changes: watch::Receiver<()>,
) {
    while changes.changed().await.is_ok() {
        tokio::time::sleep(DEBOUNCE).await;
        changes.mark_unchanged();
        let names = names(dir).unwrap_or_default();
        for name in &names {
            files.follow_link(&dir.join(name));
        }
        for slot in slots.values() {
            slot.send_replace(());
        }
        for name in names {
            if !slots.contains_key(&name) && add(shared, dir, name, &mut slots).await.is_err() {
                return;
            }
        }
    }
}

impl Slot {
    async fn run(mut self, mut changes: watch::Receiver<()>) {
        loop {
            // Without a watcher there are no changes, but the plugin still has to be stopped
            // when it breaks a limit.
            let changed = async {
                match changes.changed().await {
                    Ok(()) => {}
                    Err(_) => std::future::pending().await,
                }
            };
            let stopped = async {
                match &self.running {
                    Some((running, _)) => running.stopped().await,
                    None => std::future::pending().await,
                }
            };
            let reason = tokio::select! {
                () = changed => None,
                reason = stopped => Some(reason),
            };
            match reason {
                None => self.update().await,
                Some(reason) => self.abort(reason).await,
            }
        }
    }

    async fn abort(&mut self, reason: js_engine::StopReason) {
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
            Ok(source) => self.replace(source).await,
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            let kept = match self.running {
                Some(_) => ", so the earlier version stays",
                None => "",
            };
            tracing::warn!(plugin = %self.name, "a JS plugin cannot be loaded{kept}: {error}");
        }
    }

    async fn replace(&mut self, source: Source) -> Result<(), String> {
        // The new version can still fail here without any harm.
        let loaded = Loaded::new(&self.shared, &self.name, &source).await?;
        // Both versions would register the same names.
        let old = self.running.take();
        let old = match old {
            Some((running, source)) => {
                running.dispose().await;
                Some(source)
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
        if let Some(old) = old {
            let again = match Loaded::new(&self.shared, &self.name, &old).await {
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
