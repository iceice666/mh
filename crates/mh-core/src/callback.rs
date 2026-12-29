use std::fmt;
use std::future::Future;
use std::sync::{Arc, Weak};

use futures_util::future::BoxFuture;

use crate::scope::{InvokeError, Scope, invoke};

type CallbackFn<A, R> = dyn Fn(A) -> BoxFuture<'static, R> + Send + Sync;

/// The scope of a [`Callback`] has ended, ended during the call, or the callback
/// panicked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the scope of the callback is gone")]
pub struct Gone;

/// An async function of one plugin that other plugins can call. Make one with
/// [`Context::callback`](crate::Context::callback).
///
/// A callback can be cloned and stored anywhere. It does not keep its scope alive:
/// when the scope is disposed, running calls are cancelled, the function is dropped,
/// and every call returns [`Gone`].
pub struct Callback<A, R> {
    shared: Arc<Shared<A, R>>,
}

struct Shared<A, R> {
    scope: Weak<Scope>,
    /// The key of the function in the scope.
    id: u64,
    func: Weak<CallbackFn<A, R>>,
}

impl<A, R> Callback<A, R>
where
    A: Send + 'static,
    R: Send + 'static,
{
    pub(crate) fn new<F, Fut>(scope: &Arc<Scope>, func: F) -> Self
    where
        F: Fn(A) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
    {
        let func: Arc<CallbackFn<A, R>> = Arc::new(move |args| Box::pin(func(args)));
        let weak = Arc::downgrade(&func);
        // The scope owns the function. If the scope has ended, the function is dropped
        // here and the callback is dead from the start.
        let id = scope.add_callback(Box::new(func)).unwrap_or(u64::MAX);
        Self {
            shared: Arc::new(Shared {
                scope: Arc::downgrade(scope),
                id,
                func: weak,
            }),
        }
    }

    /// Calls the function and waits for its result.
    ///
    /// Dropping the returned future cancels the call.
    pub async fn call(&self, args: A) -> Result<R, Gone> {
        let scope = self.shared.scope.upgrade().ok_or(Gone)?;
        let permit = scope.begin_invocation().ok_or(Gone)?;
        let func = self.shared.func.upgrade().ok_or(Gone)?;
        match invoke(&scope, permit, async move { func(args).await }, None).await {
            Ok(result) => Ok(result),
            Err(InvokeError::Panicked(panic)) => {
                tracing::warn!(scope = %scope.path, %panic, "a callback panicked");
                Err(Gone)
            }
            Err(InvokeError::TimedOut | InvokeError::Disposed) => Err(Gone),
        }
    }
}

impl<A, R> Clone for Callback<A, R> {
    fn clone(&self) -> Self {
        Self {
            shared: self.shared.clone(),
        }
    }
}

impl<A, R> fmt::Debug for Callback<A, R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Callback").finish_non_exhaustive()
    }
}

impl<A, R> Drop for Shared<A, R> {
    fn drop(&mut self) {
        // Nothing can call the function any more, so the scope does not have to keep it.
        if let Some(scope) = self.scope.upgrade() {
            scope.remove_callback(self.id);
        }
    }
}
