//! The runtime: the plugin table, the Service table and the lifecycle of each plugin.
//!
//! All state changes happen under one lock, in `State`. Work that takes time (`apply`,
//! dispose) runs on tasks of the runtime, so it goes on when the caller of `enable` or
//! `disable` is dropped. After every change, `reconcile` starts the plugins whose
//! Services are now available.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::FutureExt;
use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::context::Context;
use crate::error::{Error, Result};
use crate::event::Handlers;
use crate::plugin::{Manifest, Plugin, PluginState, PluginStatus};
use crate::scope::{Scope, drop_guarded, lock, panic_message};
use crate::service::{ServiceEntry, ServiceKey};

mod reconfigure;

/// The time limits of a runtime. The defaults are the values in `plans/decisions.md`.
#[derive(Clone, Debug)]
pub struct Limits {
    /// For one scope: the time to cancel handlers and callbacks, end the tasks and run
    /// the effects. The time of child scopes and of consumers is not part of it.
    pub dispose_timeout: Duration,
    /// After `dispose_timeout` is over, each effect that is left still gets this long.
    pub effect_timeout: Duration,
    /// How long tasks get to end by themselves before they are aborted. It is part of
    /// `dispose_timeout`.
    pub task_grace: Duration,
    /// The default limit of a notification handler.
    pub notification_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            dispose_timeout: Duration::from_secs(5),
            effect_timeout: Duration::from_secs(1),
            task_grace: Duration::from_secs(1),
            notification_timeout: Duration::from_secs(5),
        }
    }
}

/// Runs a set of plugins. Only the host uses it: `mh-cli` and tests. Plugins do not
/// get it.
///
/// A `Runtime` is a handle: clones control the same runtime. Call
/// [`shutdown`](Self::shutdown) before the last handle is dropped. Without it the
/// tasks of the plugins are stopped, but their effects do not run.
///
/// A plugin that holds a `Runtime`, like `host-admin`, keeps the runtime alive, so
/// for such a runtime nothing happens when the host drops its handles.
#[derive(Clone)]
pub struct Runtime {
    inner: Arc<RuntimeInner>,
}

pub(crate) struct RuntimeInner {
    /// Changes to the plugin graph exclude other changes and enable/disable commands.
    graph: tokio::sync::RwLock<()>,
    limits: Limits,
    state: Mutex<State>,
    pub(crate) handlers: Handlers,
    /// Counts the state changes. Waiters look at the state again after each change.
    changed: watch::Sender<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Before `start`: plugins can be added.
    Building,
    Running,
    ShutDown,
}

struct State {
    phase: Phase,
    /// The tokio runtime that `start` was called on.
    handle: Option<Handle>,
    /// In the order of `add`.
    slots: Vec<Slot>,
    /// The published Services. `start` makes sure that a key has one provider.
    services: HashMap<ServiceKey, ServiceEntry>,
}

struct Slot {
    plugin: Arc<dyn Plugin>,
    manifest: Arc<Manifest>,
    state: PluginState,
    error: Option<String>,
    /// The scope, while the state is `Applying`, `Active` or `Disposing`.
    scope: Option<Arc<Scope>>,
    /// Cancels `apply`, while the state is `Applying`.
    cancel_apply: Option<CancellationToken>,
    /// Where the plugin goes when it has stopped. Set while it is stopping.
    after: Option<After>,
}

/// The state of a plugin after its scope was disposed.
enum After {
    /// A required Service was withdrawn.
    Pending,
    /// `apply` failed.
    Failed(String),
    /// The host disabled the plugin.
    Disabled,
}

impl After {
    /// Combines two requests to stop: `Disabled` wins, then `Failed`.
    fn merge(current: Option<After>, new: After) -> After {
        match (current, new) {
            (Some(After::Disabled), _) | (_, After::Disabled) => After::Disabled,
            (Some(After::Failed(error)), _) | (_, After::Failed(error)) => After::Failed(error),
            (_, After::Pending) => After::Pending,
        }
    }
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new()
    }
}

impl Runtime {
    pub fn new() -> Self {
        Self::with_limits(Limits::default())
    }

    pub fn with_limits(limits: Limits) -> Self {
        Self {
            inner: Arc::new(RuntimeInner {
                graph: tokio::sync::RwLock::new(()),
                limits,
                state: Mutex::new(State {
                    phase: Phase::Building,
                    handle: None,
                    slots: Vec::new(),
                    services: HashMap::new(),
                }),
                handlers: Handlers::new(),
                changed: watch::Sender::new(0),
            }),
        }
    }

    /// Adds a plugin. Only possible before [`start`](Self::start).
    pub fn add(&self, plugin: Arc<dyn Plugin>) -> Result<()> {
        let mut manifest = plugin.manifest();
        if manifest.name.is_empty() || manifest.name.contains('/') {
            return Err(Error::InvalidName(manifest.name.to_string()));
        }
        dedup(&mut manifest.requires);
        dedup(&mut manifest.provides);

        let mut state = lock(&self.inner.state);
        match state.phase {
            Phase::Building => {}
            Phase::Running => return Err(Error::AlreadyStarted),
            Phase::ShutDown => return Err(Error::ShutDown),
        }
        if state.index_of(manifest.name).is_ok() {
            return Err(Error::DuplicatePlugin(manifest.name.to_string()));
        }
        state.slots.push(Slot {
            plugin,
            manifest: Arc::new(manifest),
            state: PluginState::Pending,
            error: None,
            scope: None,
            cancel_apply: None,
            after: None,
        });
        Ok(())
    }

    /// Checks the manifests, then starts all plugins. Returns when no plugin is
    /// `Applying` or `Disposing`.
    ///
    /// Returns an error when two plugins provide the same Service or when `requires`
    /// has a cycle. A plugin that fails in `apply`, or that waits for a Service that
    /// nobody provides, is not an error here: see [`status`](Self::status).
    ///
    /// Must be called on a tokio runtime. The tasks of the plugins run on it.
    pub async fn start(&self) -> Result<()> {
        {
            let mut state = lock(&self.inner.state);
            match state.phase {
                Phase::Building => {}
                Phase::Running => return Err(Error::AlreadyStarted),
                Phase::ShutDown => return Err(Error::ShutDown),
            }
            let providers = state.providers()?;
            state.check_cycles(&providers)?;
            state.handle = Some(Handle::current());
            state.phase = Phase::Running;
            self.inner.reconcile(&mut state);
        }
        self.inner.wait_until_quiet().await;
        Ok(())
    }

    /// Disposes a plugin and keeps it `Disabled`. Returns when no plugin is `Applying`
    /// or `Disposing`.
    ///
    /// The plugins that require its Services are disposed first and wait in `Pending`.
    /// Returns [`Error::Unclean`] when the plugin did not end cleanly.
    pub async fn disable(&self, name: &str) -> Result<()> {
        let _graph = self.inner.graph.read().await;
        {
            let mut state = lock(&self.inner.state);
            if state.phase == Phase::ShutDown {
                return Err(Error::ShutDown);
            }
            let index = state.index_of(name)?;
            let slot = &mut state.slots[index];
            match slot.state {
                PluginState::Pending | PluginState::Failed | PluginState::Disabled => {
                    slot.state = PluginState::Disabled;
                    slot.error = None;
                }
                PluginState::Unclean => return Err(Error::Unclean(name.to_string())),
                PluginState::Applying | PluginState::Active | PluginState::Disposing => {
                    self.inner.stop(&mut state, index, After::Disabled);
                }
            }
        }
        self.inner.notify();
        self.inner.wait_until_quiet().await;

        let state = lock(&self.inner.state);
        let index = state.index_of(name)?;
        match state.slots[index].state {
            PluginState::Unclean => Err(Error::Unclean(name.to_string())),
            _ => Ok(()),
        }
    }

    /// Enables a `Disabled` or `Failed` plugin again. Returns when no plugin is
    /// `Applying` or `Disposing`.
    ///
    /// Like [`start`](Self::start), this does not report a failure of `apply`.
    /// Returns [`Error::Unclean`] for a plugin that did not end cleanly.
    pub async fn enable(&self, name: &str) -> Result<()> {
        let _graph = self.inner.graph.read().await;
        {
            let mut state = lock(&self.inner.state);
            if state.phase == Phase::ShutDown {
                return Err(Error::ShutDown);
            }
            let index = state.index_of(name)?;
            let slot = &mut state.slots[index];
            match slot.state {
                PluginState::Disabled | PluginState::Failed => {
                    slot.state = PluginState::Pending;
                    slot.error = None;
                }
                PluginState::Unclean => return Err(Error::Unclean(name.to_string())),
                // It is still stopping: let it start again afterwards.
                PluginState::Disposing => slot.after = Some(After::Pending),
                PluginState::Applying => {
                    if slot.after.is_some() {
                        slot.after = Some(After::Pending);
                    }
                }
                PluginState::Pending | PluginState::Active => {}
            }
            self.inner.reconcile(&mut state);
        }
        self.inner.notify();
        self.inner.wait_until_quiet().await;
        Ok(())
    }

    /// The state of every plugin, in the order of [`add`](Self::add).
    pub fn status(&self) -> Vec<PluginStatus> {
        let state = lock(&self.inner.state);
        state
            .slots
            .iter()
            .map(|slot| PluginStatus {
                name: slot.manifest.name.to_string(),
                state: slot.state,
                waiting_for: match slot.state {
                    PluginState::Pending => state.missing(&slot.manifest),
                    _ => Vec::new(),
                },
                error: slot.error.clone(),
            })
            .collect()
    }

    /// Disposes all plugins, consumers before their providers. Afterwards the runtime
    /// cannot be used again.
    pub async fn shutdown(&self) {
        {
            let mut state = lock(&self.inner.state);
            state.phase = Phase::ShutDown;
            for index in 0..state.slots.len() {
                match state.slots[index].state {
                    PluginState::Pending => state.slots[index].state = PluginState::Disabled,
                    PluginState::Applying | PluginState::Active | PluginState::Disposing => {
                        self.inner.stop(&mut state, index, After::Disabled);
                    }
                    PluginState::Failed | PluginState::Disabled | PluginState::Unclean => {}
                }
            }
        }
        self.inner.notify();
        self.inner.wait_until_quiet().await;
    }
}

fn dedup(keys: &mut Vec<ServiceKey>) {
    let mut seen = Vec::with_capacity(keys.len());
    keys.retain(|key| {
        let new = !seen.contains(key);
        seen.push(*key);
        new
    });
}

impl State {
    fn index_of(&self, name: &str) -> Result<usize> {
        self.slots
            .iter()
            .position(|slot| slot.manifest.name == name)
            .ok_or_else(|| Error::UnknownPlugin(name.to_string()))
    }

    /// No plugin is in a state that changes by itself.
    fn is_quiet(&self) -> bool {
        !self
            .slots
            .iter()
            .any(|slot| matches!(slot.state, PluginState::Applying | PluginState::Disposing))
    }

    /// The required Services that are not there. A Service whose provider is being
    /// disposed counts as not there.
    fn missing(&self, manifest: &Manifest) -> Vec<ServiceKey> {
        manifest
            .requires
            .iter()
            .filter(|key| self.services.get(key).is_none_or(|entry| entry.withdrawing))
            .copied()
            .collect()
    }

    /// The plugins that hold a scope and require a Service of plugin `index`.
    fn consumers(&self, index: usize) -> Vec<usize> {
        let provides = &self.slots[index].manifest.provides;
        self.slots
            .iter()
            .enumerate()
            .filter(|(other, slot)| {
                *other != index
                    && matches!(
                        slot.state,
                        PluginState::Applying | PluginState::Active | PluginState::Disposing
                    )
                    && slot
                        .manifest
                        .requires
                        .iter()
                        .any(|key| provides.contains(key))
            })
            .map(|(other, _)| other)
            .collect()
    }

    /// Which plugin provides each Service. An error if a Service has two providers.
    fn providers(&self) -> Result<HashMap<ServiceKey, usize>> {
        let mut providers = HashMap::new();
        for (index, slot) in self.slots.iter().enumerate() {
            for key in &slot.manifest.provides {
                if let Some(first) = providers.insert(*key, index) {
                    return Err(Error::DuplicateProvider {
                        key: *key,
                        first: self.slots[first].manifest.name.to_string(),
                        second: slot.manifest.name.to_string(),
                    });
                }
            }
        }
        Ok(providers)
    }

    /// An error if the `requires` of some plugins form a cycle.
    fn check_cycles(&self, providers: &HashMap<ServiceKey, usize>) -> Result<()> {
        #[derive(Clone, Copy, PartialEq)]
        enum Mark {
            New,
            OnPath,
            Done,
        }

        fn visit(
            index: usize,
            needs: &[Vec<usize>],
            marks: &mut [Mark],
            path: &mut Vec<usize>,
        ) -> Option<Vec<usize>> {
            marks[index] = Mark::OnPath;
            path.push(index);
            for &next in &needs[index] {
                match marks[next] {
                    Mark::OnPath => {
                        let start = path.iter().position(|&on_path| on_path == next)?;
                        return Some(path[start..].to_vec());
                    }
                    Mark::New => {
                        if let Some(cycle) = visit(next, needs, marks, path) {
                            return Some(cycle);
                        }
                    }
                    Mark::Done => {}
                }
            }
            path.pop();
            marks[index] = Mark::Done;
            None
        }

        let needs: Vec<Vec<usize>> = self
            .slots
            .iter()
            .map(|slot| {
                let requires = slot.manifest.requires.iter();
                requires
                    .filter_map(|key| providers.get(key).copied())
                    .collect()
            })
            .collect();
        let mut marks = vec![Mark::New; self.slots.len()];
        for index in 0..self.slots.len() {
            if marks[index] != Mark::New {
                continue;
            }
            if let Some(cycle) = visit(index, &needs, &mut marks, &mut Vec::new()) {
                let mut names: Vec<String> = cycle
                    .iter()
                    .map(|&member| self.slots[member].manifest.name.to_string())
                    .collect();
                // Close the cycle, so the message reads `a -> b -> a`.
                names.push(names[0].clone());
                return Err(Error::DependencyCycle(names));
            }
        }
        Ok(())
    }
}

impl RuntimeInner {
    fn notify(&self) {
        self.changed.send_modify(|count| *count += 1);
    }

    /// Waits until no plugin is `Applying` or `Disposing`.
    async fn wait_until_quiet(&self) {
        let mut changed = self.changed.subscribe();
        loop {
            if lock(&self.state).is_quiet() {
                return;
            }
            if changed.changed().await.is_err() {
                return;
            }
        }
    }

    /// Gets a published Service for `require`.
    pub(crate) fn service<T: ?Sized + Send + Sync + 'static>(
        &self,
        key: ServiceKey,
    ) -> Result<Arc<T>> {
        let state = lock(&self.state);
        state
            .services
            .get(&key)
            .filter(|entry| !entry.withdrawing)
            .and_then(|entry| entry.get::<T>())
            .ok_or(Error::ServiceUnavailable(key))
    }

    /// Starts every `Pending` plugin whose Services are all available.
    fn reconcile(self: &Arc<Self>, state: &mut State) {
        if state.phase != Phase::Running {
            return;
        }
        for index in 0..state.slots.len() {
            let slot = &state.slots[index];
            if slot.state == PluginState::Pending && state.missing(&slot.manifest).is_empty() {
                self.begin_apply(state, index);
            }
        }
    }

    fn begin_apply(self: &Arc<Self>, state: &mut State, index: usize) {
        let handle = state
            .handle
            .clone()
            .expect("a running runtime has a tokio handle");
        let slot = &mut state.slots[index];
        let scope = Scope::root(
            Arc::downgrade(self),
            handle.clone(),
            self.limits.clone(),
            slot.manifest.clone(),
        );
        let cancel = CancellationToken::new();
        slot.state = PluginState::Applying;
        slot.error = None;
        slot.after = None;
        slot.scope = Some(scope.clone());
        slot.cancel_apply = Some(cancel.clone());
        let plugin = slot.plugin.clone();
        handle.spawn(self.clone().run_apply(index, plugin, scope, cancel));
    }

    async fn run_apply(
        self: Arc<Self>,
        index: usize,
        plugin: Arc<dyn Plugin>,
        scope: Arc<Scope>,
        cancel: CancellationToken,
    ) {
        // The guard is around the whole block, not only around the polls of `apply`:
        // `apply` can panic before it returns its future, and a cancelled `apply` can
        // panic when its future is dropped.
        let outcome = AssertUnwindSafe(async {
            let apply = async { plugin.apply(Context::new(scope.clone())).await };
            tokio::select! {
                biased;
                _ = cancel.cancelled() => None,
                outcome = apply => Some(outcome),
            }
        })
        .catch_unwind()
        .await;
        let succeeded = matches!(outcome, Ok(Some(Ok(()))));
        let panicked = outcome.is_err();
        // `Ok(None)` means that `apply` was cancelled.
        let mut failure = match outcome {
            Ok(None | Some(Ok(()))) => None,
            Ok(Some(Err(error))) => Some(format!("{error:#}")),
            Err(payload) => Some(format!("apply panicked: {}", panic_message(payload))),
        };

        // Services that `apply` provided but that are not published, dropped outside
        // the lock.
        let mut unpublished = Vec::new();
        {
            let mut state = lock(&self.state);
            // A request to stop that came while `apply` ran wins over its success.
            if succeeded && state.slots[index].after.is_none() {
                let staged = scope.take_staged();
                let manifest = state.slots[index].manifest.clone();
                let not_provided: Vec<String> = manifest
                    .provides
                    .iter()
                    .filter(|key| !staged.iter().any(|(staged, _)| staged == *key))
                    .map(|key| key.to_string())
                    .collect();
                if not_provided.is_empty() {
                    for (key, mut entry) in staged {
                        entry.provider = index;
                        state.services.insert(key, entry);
                    }
                    // The handlers start in the same step as the Services appear.
                    let _ = scope.activate();
                    let slot = &mut state.slots[index];
                    slot.state = PluginState::Active;
                    slot.cancel_apply = None;
                    self.reconcile(&mut state);
                    drop(state);
                    self.notify();
                    return;
                }
                failure = Some(format!(
                    "apply returned without providing {}",
                    not_provided.join(", ")
                ));
                unpublished = staged;
            }
            let slot = &mut state.slots[index];
            slot.state = PluginState::Disposing;
            slot.cancel_apply = None;
            slot.after = Some(match (slot.after.take(), failure) {
                // A request to stop came while `apply` ran. It wins over a failure too:
                // on another thread `apply` can see the withdrawn Service and return an
                // error before it sees that it was cancelled.
                (Some(requested), failure) => {
                    match failure {
                        Some(error) if panicked => tracing::warn!(
                            plugin = slot.manifest.name,
                            %error,
                            "apply panicked while the plugin was being stopped"
                        ),
                        Some(error) => tracing::debug!(
                            plugin = slot.manifest.name,
                            %error,
                            "apply failed while the plugin was being stopped"
                        ),
                        None => {}
                    }
                    requested
                }
                (None, Some(error)) => After::Failed(error),
                (None, None) => After::Pending,
            });
        }
        drop_guarded(unpublished, "a Service");
        self.notify();

        let clean = scope.dispose().await;
        self.finish(index, clean);
    }

    /// Makes plugin `index` stop and then go to `after`. The plugin must be
    /// `Applying`, `Active` or `Disposing`.
    fn stop(self: &Arc<Self>, state: &mut State, index: usize, after: After) {
        let slot = &mut state.slots[index];
        match slot.state {
            PluginState::Applying => {
                slot.after = Some(After::merge(slot.after.take(), after));
                if let Some(cancel) = &slot.cancel_apply {
                    cancel.cancel();
                }
            }
            PluginState::Disposing => {
                slot.after = Some(After::merge(slot.after.take(), after));
            }
            PluginState::Active => {
                slot.state = PluginState::Disposing;
                slot.after = Some(after);
                let scope = slot.scope.clone().expect("an active plugin has a scope");
                // Before its consumers end, so it does not take that for a failure.
                scope.announce_stop();
                // Step 1: the Services count as gone from here on.
                for entry in state.services.values_mut() {
                    if entry.provider == index {
                        entry.withdrawing = true;
                    }
                }
                for consumer in state.consumers(index) {
                    self.stop(state, consumer, After::Pending);
                }
                let handle = state
                    .handle
                    .clone()
                    .expect("a running runtime has a tokio handle");
                handle.spawn(self.clone().run_dispose(index, scope));
            }
            PluginState::Pending
            | PluginState::Failed
            | PluginState::Disabled
            | PluginState::Unclean => {}
        }
    }

    async fn run_dispose(self: Arc<Self>, index: usize, scope: Arc<Scope>) {
        // Step 2: wait until every consumer has been disposed.
        let mut changed = self.changed.subscribe();
        loop {
            if lock(&self.state).consumers(index).is_empty() {
                break;
            }
            if changed.changed().await.is_err() {
                break;
            }
        }
        let clean = scope.dispose().await;
        self.finish(index, clean);
    }

    /// Step 7: releases the Services of plugin `index`, then sets its next state.
    fn finish(self: &Arc<Self>, index: usize, clean: bool) {
        let name;
        let mut released = Vec::new();
        {
            let mut state = lock(&self.state);
            name = state.slots[index].manifest.name;
            let keys: Vec<ServiceKey> = state
                .services
                .iter()
                .filter(|(_, entry)| entry.provider == index)
                .map(|(key, _)| *key)
                .collect();
            for key in keys {
                let consumers: Vec<&'static str> = state
                    .slots
                    .iter()
                    .filter(|slot| slot.manifest.requires.contains(&key))
                    .map(|slot| slot.manifest.name)
                    .collect();
                if let Some(entry) = state.services.remove(&key) {
                    released.push((key, consumers, entry));
                }
            }
        }

        // The plugin is still `Disposing` here. A provider that waits for this plugin
        // goes on only when these objects are gone, because they can hold its Service.
        //
        // Drop every `Arc` of the runtime before the check: one object can provide two
        // contracts.
        let mut probes = Vec::new();
        for (key, consumers, entry) in released {
            match std::panic::catch_unwind(AssertUnwindSafe(|| entry.release())) {
                Ok(probe) => probes.push((key, consumers, probe)),
                Err(payload) => tracing::warn!(
                    service = %key,
                    provider = name,
                    panic = %panic_message(payload),
                    "a Service panicked when it was dropped"
                ),
            }
        }
        // A Service that is still referenced now was kept outside a scope. An unclean
        // plugin is not checked, because its own tasks can still hold the Service.
        if cfg!(debug_assertions) && clean {
            for (key, consumers, probe) in probes {
                let references = probe();
                if references > 0 {
                    tracing::warn!(
                        service = %key,
                        provider = name,
                        consumers = %consumers.join(", "),
                        references,
                        "a Service is still referenced after its provider was disposed"
                    );
                }
            }
        }
        if !clean {
            tracing::warn!(
                plugin = name,
                "the plugin did not end cleanly and stays off until the process restarts"
            );
        }

        {
            let mut state = lock(&self.state);
            let shut_down = state.phase == Phase::ShutDown;
            let slot = &mut state.slots[index];
            slot.scope = None;
            slot.cancel_apply = None;
            let after = slot.after.take().unwrap_or(After::Pending);
            if !clean {
                slot.state = PluginState::Unclean;
                slot.error = Some("the dispose did not finish in time".to_string());
            } else {
                match after {
                    After::Pending if shut_down => slot.state = PluginState::Disabled,
                    After::Pending => slot.state = PluginState::Pending,
                    After::Disabled => slot.state = PluginState::Disabled,
                    After::Failed(error) => {
                        slot.state = PluginState::Failed;
                        slot.error = Some(error);
                    }
                }
            }
            self.reconcile(&mut state);
        }
        self.notify();
    }
}

impl Drop for RuntimeInner {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(|error| error.into_inner());
        for slot in &state.slots {
            if let Some(cancel) = &slot.cancel_apply {
                cancel.cancel();
            }
            if let Some(scope) = &slot.scope {
                scope.abandon();
            }
        }
    }
}
