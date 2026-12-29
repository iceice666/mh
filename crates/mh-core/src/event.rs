//! Events: the two modes, the handler table and the dispatch.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use futures_util::future::BoxFuture;

use crate::scope::{InvokeError, Scope, invoke, lock};

/// An event type. `Mode` decides what a handler gets and returns, and what
/// [`Context::emit`](crate::Context::emit) returns.
///
/// ```
/// # use mh_core::{Event, Interception};
/// struct ToolBefore {
///     name: String,
/// }
///
/// impl Event for ToolBefore {
///     const NAME: &'static str = "tool.before";
///     type Mode = Interception;
/// }
/// ```
pub trait Event: Send + Sized + 'static {
    const NAME: &'static str;
    /// [`Notification`] or [`Interception`].
    type Mode: EventMode<Self>;
}

/// The mode of an event. Only [`Notification`] and [`Interception`] implement it.
pub trait EventMode<E: Event>: sealed::Sealed + 'static {
    /// What a handler gets.
    type Input: Send + 'static;
    /// What a handler returns when it succeeds.
    type HandlerOutput: Send + 'static;
    /// What `emit` returns.
    type Output: Send;

    #[doc(hidden)]
    fn dispatch(dispatch: Dispatch<E>, event: E) -> impl Future<Output = Self::Output> + Send;

    /// The result of an `emit` from a scope that has ended.
    #[doc(hidden)]
    fn emitter_closed(scope: &str) -> Self::Output;
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for super::Notification {}
    impl Sealed for super::Interception {}
}

pub(crate) type Input<E> = <<E as Event>::Mode as EventMode<E>>::Input;
pub(crate) type HandlerOutput<E> = <<E as Event>::Mode as EventMode<E>>::HandlerOutput;
pub(crate) type Output<E> = <<E as Event>::Mode as EventMode<E>>::Output;
pub(crate) type HandlerFn<E> =
    Arc<dyn Fn(Input<E>) -> BoxFuture<'static, anyhow::Result<HandlerOutput<E>>> + Send + Sync>;

/// An event handler: an async function from the input of the mode to
/// `anyhow::Result` of the handler output of the mode.
///
/// A closure has to name the type of its argument, because the compiler does not
/// infer it here: `|event: Arc<MyEvent>|` for a notification, `|event: MyEvent|` for an
/// interception. An `async fn` works as it is.
pub trait Handler<E: Event>: Send + Sync + 'static {
    fn call(&self, input: Input<E>) -> BoxFuture<'static, anyhow::Result<HandlerOutput<E>>>;
}

impl<E, F, Fut> Handler<E> for F
where
    E: Event,
    F: Fn(Input<E>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = anyhow::Result<HandlerOutput<E>>> + Send + 'static,
{
    fn call(&self, input: Input<E>) -> BoxFuture<'static, anyhow::Result<HandlerOutput<E>>> {
        Box::pin(self(input))
    }
}

/// Mode for state changes and UI updates. All handlers are called in order. An error
/// or a timeout of a handler is only logged.
pub struct Notification;

/// Mode for checks and rewrites. The handlers are called one after the other. Each can
/// rewrite the event or reject it. An error or a timeout of a handler is a rejection.
pub struct Interception;

/// Options for [`Context::on_with`](crate::Context::on_with).
#[derive(Clone, Debug, Default)]
pub struct HandlerOpts {
    /// Handlers with a smaller number run first. The default is 0.
    pub priority: i32,
    /// `None` uses the default of the mode: no limit for an interception, the
    /// notification limit of the runtime for a notification.
    pub timeout: Option<Duration>,
}

/// What the handler of an interception returns.
#[derive(Debug)]
pub enum Intercept<E> {
    /// Give the event to the next handler. The handler can rewrite it first.
    Continue(E),
    /// Reject the event with a reason. The handlers after this one do not run.
    Reject(String),
}

/// What `emit` returns when an interception was rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rejected {
    /// The scope of the handler, for example `js-host/word-count`.
    pub by: String,
    pub cause: RejectCause,
}

/// Why an interception was rejected. Only `Handler` is a decision. The other three
/// mean that something went wrong.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RejectCause {
    /// The handler returned [`Intercept::Reject`].
    Handler(String),
    /// The handler returned an error or panicked.
    Error(String),
    /// The handler took too long.
    Timeout,
    /// The scope of the handler ended during the call. `emit` also returns this cause,
    /// with the scope of the sender in `by`, when the scope of the sender has ended.
    Disposed,
}

impl fmt::Display for Rejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.cause {
            RejectCause::Handler(reason) => write!(f, "rejected by `{}`: {reason}", self.by),
            RejectCause::Error(error) => write!(f, "the handler of `{}` failed: {error}", self.by),
            RejectCause::Timeout => write!(f, "the handler of `{}` took too long", self.by),
            RejectCause::Disposed => write!(f, "the scope `{}` ended", self.by),
        }
    }
}

impl std::error::Error for Rejected {}

/// The handlers that one `emit` calls, decided when the `emit` starts.
#[doc(hidden)]
pub struct Dispatch<E> {
    pub(crate) targets: Vec<Target>,
    pub(crate) notification_timeout: Duration,
    pub(crate) event: PhantomData<fn(E)>,
}

pub(crate) struct Target {
    scope: Arc<Scope>,
    timeout: Option<Duration>,
    /// Weak, so that an `emit` in progress does not keep the handler of an unloaded
    /// plugin alive.
    func: Weak<dyn Any + Send + Sync>,
}

impl Target {
    /// Reserves a call of this handler. Returns `None` when its scope has ended.
    fn begin<E: Event>(
        &self,
    ) -> Option<(
        tokio_util::task::task_tracker::TaskTrackerToken,
        HandlerFn<E>,
    )> {
        let permit = self.scope.begin_invocation()?;
        let func = self.func.upgrade()?;
        let func = func
            .downcast_ref::<HandlerFn<E>>()
            .expect("the handler table is keyed by the event type")
            .clone();
        Some((permit, func))
    }
}

impl<E: Event<Mode = Notification> + Sync> EventMode<E> for Notification {
    type Input = Arc<E>;
    type HandlerOutput = ();
    type Output = ();

    async fn dispatch(dispatch: Dispatch<E>, event: E) {
        let event = Arc::new(event);
        for target in &dispatch.targets {
            let Some((permit, func)) = target.begin::<E>() else {
                continue;
            };
            let input = event.clone();
            let timeout = target.timeout.unwrap_or(dispatch.notification_timeout);
            let scope = &target.scope;
            match invoke(
                scope,
                permit,
                async move { func(input).await },
                Some(timeout),
            )
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::warn!(
                    scope = %scope.path,
                    event = E::NAME,
                    error = %format!("{error:#}"),
                    "a notification handler failed"
                ),
                Err(InvokeError::Panicked(panic)) => tracing::warn!(
                    scope = %scope.path,
                    event = E::NAME,
                    %panic,
                    "a notification handler panicked"
                ),
                Err(InvokeError::TimedOut) => tracing::warn!(
                    scope = %scope.path,
                    event = E::NAME,
                    ?timeout,
                    "a notification handler took too long"
                ),
                Err(InvokeError::Disposed) => {}
            }
        }
    }

    fn emitter_closed(_scope: &str) {}
}

impl<E: Event<Mode = Interception>> EventMode<E> for Interception {
    type Input = E;
    type HandlerOutput = Intercept<E>;
    type Output = Result<E, Rejected>;

    async fn dispatch(dispatch: Dispatch<E>, mut event: E) -> Result<E, Rejected> {
        for target in &dispatch.targets {
            let Some((permit, func)) = target.begin::<E>() else {
                continue;
            };
            let scope = &target.scope;
            let call = async move { func(event).await };
            let cause = match invoke(scope, permit, call, target.timeout).await {
                Ok(Ok(Intercept::Continue(next))) => {
                    event = next;
                    continue;
                }
                Ok(Ok(Intercept::Reject(reason))) => RejectCause::Handler(reason),
                Ok(Err(error)) => RejectCause::Error(format!("{error:#}")),
                Err(InvokeError::Panicked(panic)) => {
                    tracing::warn!(
                        scope = %scope.path,
                        event = E::NAME,
                        %panic,
                        "an interception handler panicked"
                    );
                    RejectCause::Error(format!("the handler panicked: {panic}"))
                }
                Err(InvokeError::TimedOut) => RejectCause::Timeout,
                Err(InvokeError::Disposed) => RejectCause::Disposed,
            };
            return Err(Rejected {
                by: scope.path.clone(),
                cause,
            });
        }
        Ok(event)
    }

    fn emitter_closed(scope: &str) -> Result<E, Rejected> {
        Err(Rejected {
            by: scope.to_string(),
            cause: RejectCause::Disposed,
        })
    }
}

pub(crate) struct Entry {
    /// Counts up over the whole runtime, so it gives the order of registration.
    id: u64,
    priority: i32,
    timeout: Option<Duration>,
    scope: Arc<Scope>,
    /// Holds a `HandlerFn<E>`.
    func: Arc<dyn Any + Send + Sync>,
}

impl Entry {
    /// Handlers run by priority, then by the path of their scope, then in the order of
    /// registration.
    fn order(&self) -> (i32, &str, u64) {
        (self.priority, &self.scope.path, self.id)
    }
}

/// All handlers of a runtime, by event type. Each list is sorted in call order.
pub(crate) struct Handlers {
    next_id: AtomicU64,
    by_event: Mutex<HashMap<TypeId, Vec<Entry>>>,
}

impl Handlers {
    pub(crate) fn new() -> Self {
        Self {
            next_id: AtomicU64::new(0),
            by_event: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn insert(
        &self,
        event: TypeId,
        scope: Arc<Scope>,
        opts: HandlerOpts,
        func: Arc<dyn Any + Send + Sync>,
    ) -> u64 {
        let mut by_event = lock(&self.by_event);
        // Taken under the lock, so the ids in a list follow the order of insertion.
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let entries = by_event.entry(event).or_default();
        let entry = Entry {
            id,
            priority: opts.priority,
            timeout: opts.timeout,
            scope,
            func,
        };
        let at = entries.partition_point(|other| other.order() < entry.order());
        entries.insert(at, entry);
        id
    }

    /// Removes handlers and returns them, so that the caller drops the functions
    /// outside the lock.
    pub(crate) fn remove(&self, handlers: &[(TypeId, u64)]) -> Vec<Entry> {
        let mut by_event = lock(&self.by_event);
        let mut removed = Vec::new();
        for (event, id) in handlers {
            let Some(entries) = by_event.get_mut(event) else {
                continue;
            };
            if let Some(at) = entries.iter().position(|entry| entry.id == *id) {
                removed.push(entries.remove(at));
            }
            if entries.is_empty() {
                by_event.remove(event);
            }
        }
        removed
    }

    /// The handlers that an `emit` starting now calls, in call order.
    pub(crate) fn snapshot(&self, event: TypeId) -> Vec<Target> {
        let by_event = lock(&self.by_event);
        let Some(entries) = by_event.get(&event) else {
            return Vec::new();
        };
        entries
            .iter()
            .filter(|entry| entry.scope.is_live())
            .map(|entry| Target {
                scope: entry.scope.clone(),
                timeout: entry.timeout,
                func: Arc::downgrade(&entry.func),
            })
            .collect()
    }
}
