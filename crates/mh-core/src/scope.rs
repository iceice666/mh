//! A scope owns everything that a plugin, or a part of a plugin, registered.
//!
//! The steps of [`Scope::dispose`] are the steps 3 to 6 of "Dispose 的順序" in
//! `plans/runtime-core.md`. The runtime does the steps that concern Services.

use std::any::{Any, TypeId};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::mem;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use tokio::runtime::Handle;
use tokio::sync::{oneshot, watch};
use tokio::task::AbortHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tokio_util::task::task_tracker::TaskTrackerToken;

use crate::error::{Error, Result};
use crate::event::HandlerOpts;
use crate::plugin::Manifest;
use crate::runtime::{Limits, RuntimeInner};
use crate::service::{ServiceEntry, ServiceKey};

/// Locks a mutex. The core runs no plugin code while it holds a lock, so a poisoned
/// lock still guards consistent data.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The text of a panic, for the log.
pub(crate) fn panic_message(payload: Box<dyn Any + Send>) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "the panic has no text".to_string()
    }
}

/// Drops a value that plugin code made. A panic of its `Drop` is logged and goes no
/// further.
pub(crate) fn drop_guarded<T>(value: T, what: &str) {
    if let Err(payload) = std::panic::catch_unwind(AssertUnwindSafe(move || drop(value))) {
        tracing::warn!(panic = %panic_message(payload), "{what} panicked when it was dropped");
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Registrations are accepted.
    Open,
    /// The dispose has started. Nothing new is accepted.
    Closing,
    /// The dispose has ended.
    Closed,
}

pub(crate) struct Scope {
    pub(crate) rt: Weak<RuntimeInner>,
    pub(crate) handle: Handle,
    pub(crate) limits: Limits,
    /// The manifest of the plugin that this scope belongs to.
    pub(crate) manifest: Arc<Manifest>,
    /// The plugin name, then the names of the child scopes: `js-host/word-count`.
    pub(crate) path: String,
    /// The last part of `path`.
    name: String,
    /// `None` for the scope of a plugin.
    parent: Option<Weak<Scope>>,
    /// Cancelled when the dispose starts.
    token: CancellationToken,
    /// Cancelled when it is certain that the scope will end.
    stopping: CancellationToken,
    /// Handlers of this scope get events only after this is set. For the scope of a
    /// plugin the runtime sets it when `apply` succeeds.
    activated: AtomicBool,
    /// Running handler and callback calls.
    invocations: TaskTracker,
    /// Tasks from `spawn`.
    tasks: TaskTracker,
    state: Mutex<State>,
    /// The result of the dispose, once one has started. `Some(true)` is a clean end.
    disposal: Mutex<Option<watch::Receiver<Option<bool>>>>,
}

struct State {
    phase: Phase,
    /// `apply` is running, so `provide` is allowed. Only for the scope of a plugin.
    applying: bool,
    /// Services from `provide`, which the runtime publishes when `apply` succeeds.
    staged: Vec<(ServiceKey, ServiceEntry)>,
    effects: Vec<BoxFuture<'static, ()>>,
    aborts: Vec<AbortHandle>,
    /// Remove finished tasks from `aborts` when it reaches this length.
    prune_aborts_at: usize,
    handlers: Vec<(TypeId, u64)>,
    /// The functions of the callbacks. A `Callback` only has a weak pointer, so the
    /// function goes away with the scope.
    callbacks: HashMap<u64, Box<dyn Any + Send + Sync>>,
    next_callback: u64,
    /// In the order of creation.
    children: Vec<Arc<Scope>>,
    /// Names of children that did not end cleanly.
    unclean_children: HashSet<String>,
}

impl Scope {
    pub(crate) fn root(
        rt: Weak<RuntimeInner>,
        handle: Handle,
        limits: Limits,
        manifest: Arc<Manifest>,
    ) -> Arc<Self> {
        let name = manifest.name.to_string();
        Arc::new(Self::new(
            rt,
            handle,
            limits,
            manifest,
            name.clone(),
            name,
            None,
        ))
    }

    fn new(
        rt: Weak<RuntimeInner>,
        handle: Handle,
        limits: Limits,
        manifest: Arc<Manifest>,
        path: String,
        name: String,
        parent: Option<&Arc<Scope>>,
    ) -> Self {
        let stopping = parent.map(|parent| parent.stopping.child_token());
        Self {
            rt,
            handle,
            limits,
            manifest,
            path,
            name,
            token: CancellationToken::new(),
            stopping: stopping.unwrap_or_default(),
            activated: AtomicBool::new(false),
            invocations: TaskTracker::new(),
            tasks: TaskTracker::new(),
            state: Mutex::new(State {
                phase: Phase::Open,
                applying: parent.is_none(),
                staged: Vec::new(),
                effects: Vec::new(),
                aborts: Vec::new(),
                prune_aborts_at: 16,
                handlers: Vec::new(),
                callbacks: HashMap::new(),
                next_callback: 0,
                children: Vec::new(),
                unclean_children: HashSet::new(),
            }),
            parent: parent.map(Arc::downgrade),
            disposal: Mutex::new(None),
        }
    }

    pub(crate) fn is_root(&self) -> bool {
        self.parent.is_none()
    }

    pub(crate) fn closed_error(&self) -> Error {
        Error::ScopeClosed(self.path.clone())
    }

    /// The dispose has ended.
    pub(crate) fn is_closed(&self) -> bool {
        lock(&self.state).phase == Phase::Closed
    }

    /// Handlers of this scope get events: it is activated, all its parents are, and no
    /// dispose has started.
    pub(crate) fn is_live(&self) -> bool {
        if !self.activated.load(Ordering::Acquire) || self.token.is_cancelled() {
            return false;
        }
        match &self.parent {
            None => true,
            Some(parent) => parent.upgrade().is_some_and(|parent| parent.is_live()),
        }
    }

    /// Tells the scope that it will end soon.
    pub(crate) fn announce_stop(&self) {
        self.stopping.cancel();
    }

    pub(crate) fn stop_token(&self) -> CancellationToken {
        self.stopping.child_token()
    }

    /// A token for the tasks of this scope. Cancelling the returned token does not
    /// cancel the scope.
    pub(crate) fn cancel_token(&self) -> CancellationToken {
        self.token.child_token()
    }

    pub(crate) fn activate(&self) -> Result<()> {
        if lock(&self.state).phase != Phase::Open {
            return Err(self.closed_error());
        }
        self.activated.store(true, Ordering::Release);
        Ok(())
    }

    pub(crate) fn child(self: &Arc<Self>, name: &str) -> Result<Arc<Self>> {
        if name.is_empty() || name.contains('/') {
            return Err(Error::InvalidName(name.to_string()));
        }
        let mut state = lock(&self.state);
        if state.phase != Phase::Open {
            return Err(self.closed_error());
        }
        if state.unclean_children.contains(name) {
            return Err(Error::ChildUnclean {
                scope: self.path.clone(),
                name: name.to_string(),
            });
        }
        if state.children.iter().any(|child| child.name == name) {
            return Err(Error::DuplicateChild {
                scope: self.path.clone(),
                name: name.to_string(),
            });
        }
        let child = Arc::new(Self::new(
            self.rt.clone(),
            self.handle.clone(),
            self.limits.clone(),
            self.manifest.clone(),
            format!("{}/{name}", self.path),
            name.to_string(),
            Some(self),
        ));
        state.children.push(child.clone());
        Ok(child)
    }

    pub(crate) fn stage_service(&self, key: ServiceKey, entry: ServiceEntry) -> Result<()> {
        let mut state = lock(&self.state);
        if state.phase != Phase::Open {
            return Err(self.closed_error());
        }
        if !state.applying {
            return Err(Error::ProvideOutsideApply {
                plugin: self.path.clone(),
                key,
            });
        }
        if state.staged.iter().any(|(staged, _)| *staged == key) {
            return Err(Error::AlreadyProvided {
                plugin: self.path.clone(),
                key,
            });
        }
        state.staged.push((key, entry));
        Ok(())
    }

    /// Ends the `apply` phase and returns the Services that `apply` provided.
    pub(crate) fn take_staged(&self) -> Vec<(ServiceKey, ServiceEntry)> {
        let mut state = lock(&self.state);
        state.applying = false;
        mem::take(&mut state.staged)
    }

    pub(crate) fn add_effect(&self, undo: BoxFuture<'static, ()>) -> Result<()> {
        let mut state = lock(&self.state);
        if state.phase != Phase::Open {
            return Err(self.closed_error());
        }
        state.effects.push(undo);
        Ok(())
    }

    pub(crate) fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) -> Result<()> {
        let mut state = lock(&self.state);
        if state.phase != Phase::Open {
            return Err(self.closed_error());
        }
        let path = self.path.clone();
        let join = self.tasks.spawn_on(
            async move {
                if let Err(payload) = AssertUnwindSafe(task).catch_unwind().await {
                    tracing::warn!(
                        scope = %path,
                        panic = %panic_message(payload),
                        "a task panicked"
                    );
                }
            },
            &self.handle,
        );
        if state.aborts.len() >= state.prune_aborts_at {
            state.aborts.retain(|abort| !abort.is_finished());
            state.prune_aborts_at = (state.aborts.len() * 2).max(16);
        }
        state.aborts.push(join.abort_handle());
        Ok(())
    }

    pub(crate) fn add_handler(
        self: &Arc<Self>,
        event: TypeId,
        opts: HandlerOpts,
        func: Arc<dyn Any + Send + Sync>,
    ) -> Result<()> {
        let rt = self.rt.upgrade().ok_or_else(|| self.closed_error())?;
        let mut state = lock(&self.state);
        if state.phase != Phase::Open {
            return Err(self.closed_error());
        }
        let id = rt.handlers.insert(event, self.clone(), opts, func);
        state.handlers.push((event, id));
        Ok(())
    }

    /// Keeps the function of a callback. Returns `None` when the scope has ended.
    pub(crate) fn add_callback(&self, func: Box<dyn Any + Send + Sync>) -> Option<u64> {
        let mut state = lock(&self.state);
        if state.phase != Phase::Open {
            return None;
        }
        let id = state.next_callback;
        state.next_callback += 1;
        state.callbacks.insert(id, func);
        Some(id)
    }

    /// Drops the function of a callback that nothing can call any more.
    pub(crate) fn remove_callback(&self, id: u64) {
        let func = lock(&self.state).callbacks.remove(&id);
        drop(func);
    }

    /// Reserves a handler or callback call. Returns `None` when the dispose has started.
    /// The dispose waits until the returned token is dropped.
    pub(crate) fn begin_invocation(&self) -> Option<TaskTrackerToken> {
        let state = lock(&self.state);
        (state.phase == Phase::Open).then(|| self.invocations.token())
    }

    /// Disposes this scope and returns whether it ended cleanly.
    ///
    /// The work runs on a task of its own, so it goes on when the caller is dropped.
    /// Later calls wait for the same dispose.
    pub(crate) async fn dispose(self: &Arc<Self>) -> bool {
        let mut result = self.begin_dispose();
        match result.wait_for(Option::is_some).await {
            Ok(clean) => clean.unwrap_or(false),
            // The task that does the dispose is gone, because the tokio runtime is
            // shutting down.
            Err(_) => false,
        }
    }

    /// Starts the dispose if it has not started, and returns where its result appears.
    fn begin_dispose(self: &Arc<Self>) -> watch::Receiver<Option<bool>> {
        let mut disposal = lock(&self.disposal);
        if let Some(result) = &*disposal {
            return result.clone();
        }
        let (done, result) = watch::channel(None);
        *disposal = Some(result.clone());
        let scope = self.clone();
        self.handle.spawn(async move {
            let clean = scope.teardown().await;
            scope.leave_parent(clean);
            done.send_replace(Some(clean));
        });
        result
    }

    async fn teardown(self: &Arc<Self>) -> bool {
        let mut clean = true;
        // Time left for the steps 3, 5 and 6 together.
        let mut left = self.limits.dispose_timeout;

        // Step 3: take no new events, cancel the token, cancel the running handlers and
        // callbacks.
        let (handlers, callbacks) = {
            let mut state = lock(&self.state);
            state.phase = Phase::Closing;
            state.applying = false;
            (
                mem::take(&mut state.handlers),
                mem::take(&mut state.callbacks),
            )
        };
        self.announce_stop();
        self.token.cancel();
        if let Some(rt) = self.rt.upgrade() {
            drop_guarded(rt.handlers.remove(&handlers), "a handler");
        }
        drop_guarded(callbacks, "a callback");
        self.invocations.close();
        let limit = left;
        if !within(&mut left, limit, self.invocations.wait()).await {
            clean = false;
            tracing::warn!(
                scope = %self.path,
                "dispose: a handler or callback did not stop, so the scope is not clean"
            );
        }

        // Step 4: the child scopes, newest first. Their time is their own.
        loop {
            let Some(child) = lock(&self.state).children.last().cloned() else {
                break;
            };
            if !child.dispose().await {
                clean = false;
            }
            lock(&self.state)
                .children
                .retain(|other| !Arc::ptr_eq(other, &child));
        }

        // Step 5: the tasks get a grace time to end by themselves, then they are aborted.
        self.tasks.close();
        let grace = self.limits.task_grace.min(left);
        if !within(&mut left, grace, self.tasks.wait()).await {
            let aborts = mem::take(&mut lock(&self.state).aborts);
            for abort in &aborts {
                abort.abort();
            }
            let limit = left;
            if !within(&mut left, limit, self.tasks.wait()).await {
                clean = false;
                tracing::warn!(
                    scope = %self.path,
                    "dispose: a task did not stop after abort, so the scope is not clean"
                );
            }
        }

        // Step 6: the effects, newest first. After the time is over, each remaining
        // effect still runs, with a short limit of its own.
        loop {
            let Some(effect) = lock(&self.state).effects.pop() else {
                break;
            };
            let limit = if left.is_zero() {
                self.limits.effect_timeout
            } else {
                left
            };
            let start = Instant::now();
            let mut run = self.handle.spawn(effect);
            match tokio::time::timeout(limit, &mut run).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) if error.is_panic() => {
                    tracing::warn!(
                        scope = %self.path,
                        panic = %panic_message(error.into_panic()),
                        "dispose: an effect panicked"
                    );
                }
                Ok(Err(_)) => clean = false,
                Err(_) => {
                    run.abort();
                    clean = false;
                    left = Duration::ZERO;
                    tracing::warn!(
                        scope = %self.path,
                        "dispose: an effect did not finish, so the scope is not clean"
                    );
                }
            }
            left = left.saturating_sub(start.elapsed());
        }

        let (staged, unclean_child) = {
            let mut state = lock(&self.state);
            state.phase = Phase::Closed;
            (
                mem::take(&mut state.staged),
                !state.unclean_children.is_empty(),
            )
        };
        drop_guarded(staged, "a Service");
        clean && !unclean_child
    }

    /// Removes this scope from its parent. An unclean child keeps its name taken and
    /// makes the parent unclean when the parent is disposed.
    fn leave_parent(self: &Arc<Self>, clean: bool) {
        let Some(parent) = self.parent.as_ref().and_then(Weak::upgrade) else {
            return;
        };
        let mut state = lock(&parent.state);
        state.children.retain(|child| !Arc::ptr_eq(child, self));
        if !clean {
            state.unclean_children.insert(self.name.clone());
        }
    }

    /// Stops the tasks of this scope without a dispose, and drops what it holds. Only
    /// for a runtime that is dropped without `shutdown`: effects do not run.
    pub(crate) fn abandon(&self) {
        let (aborts, children, held) = {
            let mut state = lock(&self.state);
            state.phase = Phase::Closing;
            state.applying = false;
            (
                mem::take(&mut state.aborts),
                state.children.clone(),
                // An effect or a callback can hold a `Context` of this scope. Dropping
                // them here breaks that cycle.
                (
                    mem::take(&mut state.effects),
                    mem::take(&mut state.callbacks),
                    mem::take(&mut state.staged),
                ),
            )
        };
        self.announce_stop();
        self.token.cancel();
        for abort in &aborts {
            abort.abort();
        }
        drop_guarded(held, "an effect, callback or Service");
        for child in &children {
            child.abandon();
        }
    }
}

/// Waits for `future` for at most `limit`, and takes the time it used away from `left`.
/// Returns whether the future finished.
async fn within(left: &mut Duration, limit: Duration, future: impl Future<Output = ()>) -> bool {
    let start = Instant::now();
    let finished = tokio::time::timeout(limit, future).await.is_ok();
    *left = left.saturating_sub(start.elapsed());
    finished
}

/// Why a handler or callback call did not return a value.
pub(crate) enum InvokeError {
    Panicked(String),
    TimedOut,
    /// The scope was disposed during the call.
    Disposed,
}

/// Runs a handler or callback call on a task that its scope owns.
///
/// The call is cancelled when the scope is disposed, when the time is over, or when
/// the caller drops this future. A call that blocks its thread cannot be cancelled,
/// but the caller still gets the timeout.
pub(crate) async fn invoke<T: Send + 'static>(
    scope: &Scope,
    permit: TaskTrackerToken,
    call: impl Future<Output = T> + Send + 'static,
    timeout: Option<Duration>,
) -> Result<T, InvokeError> {
    let (mut reply, result) = oneshot::channel();
    let cancelled = scope.token.clone();
    scope.handle.spawn(async move {
        // Dropped last, after the future of the call.
        let _permit = permit;
        let outcome = tokio::select! {
            biased;
            _ = cancelled.cancelled() => Err(InvokeError::Disposed),
            _ = reply.closed() => return,
            outcome = AssertUnwindSafe(call).catch_unwind() => match outcome {
                // A call that did not stop at an `.await` ends after its scope. Its
                // result does not count.
                _ if cancelled.is_cancelled() => Err(InvokeError::Disposed),
                Ok(value) => Ok(value),
                Err(payload) => Err(InvokeError::Panicked(panic_message(payload))),
            }
        };
        let _ = reply.send(outcome);
    });
    let result = async {
        tokio::select! {
            biased;
            // The task can only vanish when the tokio runtime shuts down.
            outcome = result => outcome.unwrap_or(Err(InvokeError::Disposed)),
            // A call that blocks its thread does not answer. The caller does not wait
            // for it in a scope that has ended.
            _ = scope.token.cancelled() => Err(InvokeError::Disposed),
        }
    };
    match timeout {
        Some(limit) => {
            // A timer can only be made on the tokio runtime, and the caller can be on
            // another executor.
            let timed = {
                let _on_runtime = scope.handle.enter();
                tokio::time::timeout(limit, result)
            };
            timed.await.unwrap_or(Err(InvokeError::TimedOut))
        }
        None => result.await,
    }
}
