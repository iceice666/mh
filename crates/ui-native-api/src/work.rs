use std::time::Duration;

use futures_util::StreamExt as _;
use futures_util::stream::BoxStream;
use mh_core::Context;
use tokio::sync::{mpsc, oneshot};

/// Before a stream that ended or failed is asked for again.
const RETRY: Duration = Duration::from_secs(2);

/// A frame does not show more than this many items one by one.
const BUFFER: usize = 1024;

/// Runs work of a view as a task of its plugin, because the Services need tokio.
/// An error of the receiver means that the plugin was stopped.
pub fn on_runtime<T: Send + 'static>(
    ctx: &Context,
    work: impl Future<Output = T> + Send + 'static,
) -> oneshot::Receiver<T> {
    let (send, result) = oneshot::channel();
    let stop = ctx.cancel_token();
    // An error drops `send`.
    let _ = ctx.spawn(async move {
        tokio::select! {
            result = work => drop(send.send(result)),
            () = stop.cancelled() => {}
        }
    });
    result
}

/// What [`follow`] delivers.
#[derive(Clone, Debug, PartialEq)]
pub enum Followed<T, E> {
    /// The stream starts, again if this is not the first one. What came before counts
    /// no more.
    Start,
    Item(T),
    /// It could not start. It will be tried again.
    Failed(E),
}

/// Follows a stream of a Service for a view, until the view drops the receiver or the
/// plugin stops.
pub fn follow<T, E, F>(
    ctx: &Context,
    subscribe: impl Fn() -> F + Send + Sync + 'static,
) -> mpsc::Receiver<Followed<T, E>>
where
    T: Send + 'static,
    E: Send + 'static,
    F: Future<Output = Result<BoxStream<'static, T>, E>> + Send + 'static,
{
    let (send, items) = mpsc::channel(BUFFER);
    let (stop, closed) = (ctx.cancel_token(), send.clone());
    let work = async move {
        loop {
            match subscribe().await {
                Ok(mut stream) => {
                    let _ = send.send(Followed::Start).await;
                    while let Some(item) = stream.next().await {
                        let _ = send.send(Followed::Item(item)).await;
                    }
                }
                Err(error) => drop(send.send(Followed::Failed(error)).await),
            }
            tokio::time::sleep(RETRY).await;
        }
    };
    let _ = ctx.spawn(async move {
        tokio::select! {
            () = work => {}
            () = closed.closed() => {}
            () = stop.cancelled() => {}
        }
    });
    items
}
