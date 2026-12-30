use std::any::{Any, TypeId};
use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::callback::Callback;
use crate::error::{Error, Result};
use crate::event::{Dispatch, Event, EventMode, Handler, HandlerFn, HandlerOpts, Input, Output};
use crate::scope::Scope;
use crate::service::{ServiceEntry, ServiceKey};

/// The handle of a plugin to its scope. All primitives are methods of it.
///
/// A context can be cloned, and it still works after `apply` returned, for example to
/// `emit` from a task. After the scope has ended, its methods return an error.
#[derive(Clone)]
pub struct Context {
    scope: Arc<Scope>,
}

impl Context {
    pub(crate) fn new(scope: Arc<Scope>) -> Self {
        Self { scope }
    }

    /// The path of this scope: the plugin name, then the names of the child scopes,
    /// with `/` between them.
    pub fn path(&self) -> &str {
        &self.scope.path
    }

    /// Registers a Service. Other plugins see it after `apply` returned `Ok`. It is
    /// withdrawn when the plugin is disposed.
    ///
    /// The key must be in the `provides` of the manifest. A child scope cannot provide.
    pub fn provide<T: ?Sized + Send + Sync + 'static>(&self, service: Arc<T>) -> Result<()> {
        let key = ServiceKey::of::<T>();
        if !self.scope.is_root() {
            return Err(Error::ProvideInChild(self.scope.path.clone()));
        }
        if !self.scope.manifest.provides.contains(&key) {
            return Err(self.not_declared(key, "provides"));
        }
        // The runtime sets the provider when it publishes the entry.
        self.scope
            .stage_service(key, ServiceEntry::new(usize::MAX, service))
    }

    /// Gets a Service. The key must be in the `requires` of the manifest.
    ///
    /// Keep the returned `Arc` only in things that the scope owns: variables of
    /// `apply`, tasks from [`spawn`](Self::spawn), handlers, callbacks, effects, and
    /// the objects that this plugin provides.
    pub fn require<T: ?Sized + Send + Sync + 'static>(&self) -> Result<Arc<T>> {
        let key = ServiceKey::of::<T>();
        if !self.scope.manifest.requires.contains(&key) {
            return Err(self.not_declared(key, "requires"));
        }
        if self.scope.is_closed() {
            return Err(self.scope.closed_error());
        }
        let rt = self
            .scope
            .rt
            .upgrade()
            .ok_or_else(|| self.scope.closed_error())?;
        rt.service::<T>(key)
    }

    /// Registers an undo action. The actions of a scope run in reverse order when the
    /// scope is disposed.
    ///
    /// Register the effect on the line after the resource is made, with no `.await`
    /// in between. If this returns an error, the scope has ended and the action is
    /// dropped without running.
    pub fn effect(&self, undo: impl Future<Output = ()> + Send + 'static) -> Result<()> {
        self.scope.add_effect(Box::pin(undo))
    }

    /// Starts a task that belongs to this scope.
    ///
    /// When the scope is disposed, the token from [`cancel_token`](Self::cancel_token)
    /// is cancelled first. A task that has not ended after the grace time is aborted.
    pub fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) -> Result<()> {
        self.scope.spawn(task)
    }

    /// A token that is cancelled when the dispose of this scope starts.
    pub fn cancel_token(&self) -> CancellationToken {
        self.scope.cancel_token()
    }

    /// A token that is cancelled as soon as it is certain that this scope will end: for a
    /// plugin, before the plugins that require its Services are disposed. The scope still
    /// works until [`cancel_token`](Self::cancel_token) is cancelled.
    pub fn stop_token(&self) -> CancellationToken {
        self.scope.stop_token()
    }

    /// Listens to an event with the default options.
    ///
    /// The handler gets events only after `apply` returned `Ok`. In a child scope it
    /// also needs [`activate`](Self::activate).
    pub fn on<E: Event>(&self, handler: impl Handler<E>) -> Result<()> {
        self.on_with(HandlerOpts::default(), handler)
    }

    /// Listens to an event.
    pub fn on_with<E: Event>(&self, opts: HandlerOpts, handler: impl Handler<E>) -> Result<()> {
        let func: HandlerFn<E> = Arc::new(move |input: Input<E>| handler.call(input));
        let func: Arc<dyn Any + Send + Sync> = Arc::new(func);
        self.scope.add_handler(TypeId::of::<E>(), opts, func)
    }

    /// Sends an event and waits until all handlers are done.
    ///
    /// The handlers are decided when the call starts. A notification returns `()`. An
    /// interception returns the event after the rewrites, or a
    /// [`Rejected`](crate::Rejected).
    ///
    /// After the scope has ended, a notification is not sent, and an interception is
    /// rejected with the cause [`Disposed`](crate::RejectCause::Disposed).
    pub async fn emit<E: Event>(&self, event: E) -> Output<E> {
        let targets = match self.scope.rt.upgrade() {
            Some(rt) if !self.scope.is_closed() => rt.handlers.snapshot(TypeId::of::<E>()),
            _ => return <E::Mode as EventMode<E>>::emitter_closed(&self.scope.path),
        };
        let dispatch = Dispatch {
            targets,
            notification_timeout: self.scope.limits.notification_timeout,
            event: PhantomData,
        };
        <E::Mode as EventMode<E>>::dispatch(dispatch, event).await
    }

    /// Opens a child scope, which can be disposed by itself. It ends with this scope
    /// at the latest.
    ///
    /// A child can `require` what the manifest of the plugin lists. It cannot
    /// `provide`. Two living children of one scope cannot have the same name.
    pub fn child(&self, name: &str) -> Result<Context> {
        self.scope.child(name).map(Context::new)
    }

    /// Makes a function of this scope callable by other plugins.
    ///
    /// The callback can be called at once, also before `apply` returned. If the scope
    /// has ended, the returned callback only returns [`Gone`](crate::Gone).
    pub fn callback<A, R, F, Fut>(&self, func: F) -> Callback<A, R>
    where
        A: Send + 'static,
        R: Send + 'static,
        F: Fn(A) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
    {
        Callback::new(&self.scope, func)
    }

    /// Lets the handlers of this child scope get events. If the parent is not active
    /// yet, they start when the parent does.
    ///
    /// Returns an error on the scope of a plugin, which the runtime activates.
    pub fn activate(&self) -> Result<()> {
        if self.scope.is_root() {
            return Err(Error::NotChildScope(self.scope.path.clone()));
        }
        self.scope.activate()
    }

    /// Disposes this child scope. The parent and the other children go on.
    ///
    /// The dispose goes on when this future is dropped. If a step was abandoned, this
    /// returns an error, the name of the child cannot be used again, and the plugin
    /// becomes unclean when it is disposed.
    ///
    /// Returns an error on the scope of a plugin, which the runtime disposes.
    pub async fn dispose(&self) -> Result<()> {
        if self.scope.is_root() {
            return Err(Error::NotChildScope(self.scope.path.clone()));
        }
        if self.scope.dispose().await {
            Ok(())
        } else {
            Err(Error::DisposeTimedOut(self.scope.path.clone()))
        }
    }

    fn not_declared(&self, key: ServiceKey, list: &'static str) -> Error {
        Error::NotDeclared {
            plugin: self.scope.manifest.name.to_string(),
            key,
            list,
        }
    }
}

impl fmt::Debug for Context {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Context").field(&self.scope.path).finish()
    }
}
