use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::{SinkExt as _, StreamExt as _};
use rpc_protocol::{
    MAX_MESSAGE, Method, PING, RemoteError as _, Request, ServerMessage, UNSUBSCRIBE, WireError,
    agent::Subscribed,
};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::{Bytes, Message};

use crate::link::Socket;

/// The longest time for an answer. Some requests make the server ask somebody else.
const CALL_TIMEOUT: Duration = Duration::from_secs(90);
/// The messages that wait for the network.
const WAITING: usize = 64;
/// The events that wait for a slow subscriber, in bytes. The connection carries the
/// others too, so it does not wait: the subscription starts again where it was.
const MAX_QUEUE: usize = 4 * MAX_MESSAGE;

type Answer = Result<Value, WireError>;

struct Pending {
    answer: oneshot::Sender<Answer>,
    /// Takes the events, when the request is a subscription.
    events: Option<Sender>,
}

#[derive(Default)]
struct Routes {
    pending: HashMap<u64, Pending>,
    subs: HashMap<u64, Sender>,
}

struct Sender {
    items: mpsc::UnboundedSender<Item>,
    /// How many bytes wait.
    size: Arc<AtomicUsize>,
}

pub enum Item {
    Event(Value, usize),
    /// The server ended the subscription, and why.
    End(String),
}

/// The events of one subscription. It ends without [`Item::End`] when the connection is
/// lost, or when the subscriber was too slow.
pub struct Events {
    sub: u64,
    items: mpsc::UnboundedReceiver<Item>,
    size: Arc<AtomicUsize>,
    connection: Arc<Connection>,
}

impl Events {
    pub async fn next(&mut self) -> Option<Item> {
        let item = self.items.recv().await?;
        if let Item::Event(_, size) = item {
            self.size.fetch_sub(size, Ordering::Relaxed);
        }
        Some(item)
    }
}

impl Drop for Events {
    fn drop(&mut self) {
        let routes = &self.connection;
        routes.with(|routes| drop(routes.subs.remove(&self.sub)));
        // When there is no place for this now, the next event sends it.
        let _ = self.connection.out.try_send(routes.unsubscribe(self.sub));
    }
}

/// One connection, from the handshake until it is lost.
pub struct Connection {
    services: Vec<String>,
    out: mpsc::Sender<String>,
    next: AtomicU64,
    /// `None` after the end.
    routes: Mutex<Option<Routes>>,
}

/// Forgets a request that nobody waits for any more.
struct Forget<'a>(&'a Connection, u64);

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        self.0.with(|routes| drop(routes.pending.remove(&self.1)));
    }
}

/// Gives the end to everybody who waits for an answer or an event. Also when the plugin
/// stops and [`Connection::run`] is dropped.
struct End<'a>(&'a Connection);

impl Drop for End<'_> {
    fn drop(&mut self) {
        let routes = &self.0.routes;
        *routes.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

fn lost() -> String {
    "lost the connection to the server before it answered".to_string()
}

impl Connection {
    /// Also returns the messages for [`run`](Self::run).
    pub fn new(services: Vec<String>) -> (Arc<Self>, mpsc::Receiver<String>) {
        let (out, waiting) = mpsc::channel(WAITING);
        let connection = Arc::new(Self {
            services,
            out,
            next: AtomicU64::new(1),
            routes: Mutex::new(Some(Routes::default())),
        });
        (connection, waiting)
    }

    fn unsubscribe(&self, sub: u64) -> String {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        json!({"id": id, "method": UNSUBSCRIBE, "params": {"sub": sub}}).to_string()
    }

    fn with<T>(&self, work: impl FnOnce(&mut Routes) -> T) -> Option<T> {
        let mut routes = self.routes.lock().unwrap_or_else(PoisonError::into_inner);
        routes.as_mut().map(work)
    }

    pub async fn call<M: Method>(&self, params: M) -> Result<M::Output, M::Error> {
        let value = self.request(params, None).await?;
        read::<M>(value)
    }

    pub async fn subscribe<M: Method<Output = Subscribed>>(
        self: &Arc<Self>,
        params: M,
    ) -> Result<Events, M::Error> {
        let (sender, items) = mpsc::unbounded_channel();
        let size = Arc::new(AtomicUsize::new(0));
        let events = Sender {
            items: sender,
            size: size.clone(),
        };
        let value = self.request(params, Some(events)).await?;
        let Subscribed { sub } = read::<M>(value)?;
        Ok(Events {
            sub,
            items,
            size,
            connection: self.clone(),
        })
    }

    async fn request<M: Method>(
        &self,
        params: M,
        events: Option<Sender>,
    ) -> Result<Value, M::Error> {
        if !self.services.iter().any(|name| name == M::SERVICE) {
            return Err(WireError::not_exported(M::SERVICE).into_error());
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let request = Request {
            id,
            method: M::NAME.to_string(),
            params,
        };
        let text = serde_json::to_string(&request);
        let text = text.map_err(|e| M::Error::transport(e.to_string()))?;
        if text.len() > MAX_MESSAGE {
            return Err(WireError::too_large().into_error());
        }
        let (send, answer) = oneshot::channel();
        let pending = Pending {
            answer: send,
            events,
        };
        let known = self.with(|routes| drop(routes.pending.insert(id, pending)));
        known.ok_or_else(|| M::Error::transport(lost()))?;
        let _forget = Forget(self, id);
        let work = async {
            // When this fails, the answer fails too.
            let _ = self.out.send(text).await;
            answer.await
        };
        match tokio::time::timeout(CALL_TIMEOUT, work).await {
            Ok(Ok(Ok(value))) => Ok(value),
            Ok(Ok(Err(error))) => Err(error.into_error()),
            Ok(Err(_)) => Err(M::Error::transport(lost())),
            Err(_) => {
                let message = "the server did not answer in time";
                Err(M::Error::transport(message.to_string()))
            }
        }
    }

    /// Works until the connection is lost, and returns why it was.
    pub async fn run(&self, socket: Socket, mut waiting: mpsc::Receiver<String>) -> String {
        let _end = End(self);
        let (mut sink, mut messages) = socket.split();
        let write = async {
            let mut ping = tokio::time::interval(PING);
            loop {
                let message = tokio::select! {
                    Some(text) = waiting.recv() => Message::text(text),
                    _ = ping.tick() => Message::Ping(Bytes::new()),
                };
                if let Err(error) = sink.send(message).await {
                    return error.to_string();
                }
            }
        };
        let read = async {
            loop {
                match messages.next().await {
                    Some(Ok(Message::Text(text))) => {
                        let Ok(message) = serde_json::from_str(&text) else {
                            return "the server sent something unknown".to_string();
                        };
                        if let Some(unwanted) = self.take(message, text.len()) {
                            let _ = self.out.send(self.unsubscribe(unwanted)).await;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => return "the server left".to_string(),
                    Some(Ok(_)) => {}
                    Some(Err(error)) => return error.to_string(),
                }
            }
        };
        tokio::select! {
            why = read => why,
            why = write => why,
        }
    }

    /// Returns the number of a subscription that nobody reads.
    fn take(&self, message: ServerMessage, size: usize) -> Option<u64> {
        self.with(|routes| match message {
            ServerMessage::Result { id, result } => {
                let sub = result["sub"].as_u64();
                let Some(pending) = routes.pending.remove(&id) else {
                    // Nobody waits for the answer, so nobody reads the events either.
                    return sub;
                };
                if let (Some(sub), Some(events)) = (sub, pending.events) {
                    // Here and not in the caller: the next message can be an event.
                    routes.subs.insert(sub, events);
                }
                let _ = pending.answer.send(Ok(result));
                None
            }
            ServerMessage::Error { id, error } => {
                let pending = routes.pending.remove(&id)?;
                let _ = pending.answer.send(Err(error));
                None
            }
            ServerMessage::Event { sub, event } => {
                let Some(events) = routes.subs.get(&sub) else {
                    return Some(sub);
                };
                let waits = events.size.fetch_add(size, Ordering::Relaxed) + size;
                let sent = events.items.send(Item::Event(event, size));
                if sent.is_ok() && waits <= MAX_QUEUE {
                    return None;
                }
                routes.subs.remove(&sub);
                Some(sub)
            }
            ServerMessage::End { sub, end } => {
                let events = routes.subs.remove(&sub)?;
                let _ = events.items.send(Item::End(end));
                None
            }
        })?
    }
}

fn read<M: Method>(value: Value) -> Result<M::Output, M::Error> {
    serde_json::from_value(value).map_err(|_| {
        let message = format!("the answer to `{}` has another form", M::NAME);
        M::Error::transport(message)
    })
}

#[cfg(test)]
mod tests {
    use rpc_protocol::agent::{Cancel, WatchSessions};

    use super::*;

    fn event(sub: u64) -> ServerMessage {
        ServerMessage::Event {
            sub,
            event: json!({}),
        }
    }

    async fn subscribed(connection: &Arc<Connection>, id: u64, sub: u64) -> Events {
        let answer = async {
            tokio::task::yield_now().await;
            let result = json!({"sub": sub});
            assert_eq!(
                connection.take(ServerMessage::Result { id, result }, 1),
                None
            );
        };
        tokio::join!(connection.subscribe(WatchSessions {}), answer)
            .0
            .unwrap()
    }

    #[tokio::test]
    async fn a_slow_subscriber_loses_only_its_own_subscription() {
        let (connection, _waiting) = Connection::new(vec!["agent.service".into()]);
        let mut slow = subscribed(&connection, 1, 5).await;
        let mut other = subscribed(&connection, 2, 6).await;
        assert_eq!(connection.take(event(5), MAX_QUEUE), None);
        assert_eq!(connection.take(event(5), 1), Some(5));
        assert_eq!(connection.take(event(6), 1), None);
        // What was there before is not lost.
        assert!(matches!(slow.next().await, Some(Item::Event(..))));
        assert!(matches!(slow.next().await, Some(Item::Event(..))));
        assert!(slow.next().await.is_none());
        assert!(matches!(other.next().await, Some(Item::Event(..))));
        // What was read does not count any more.
        assert_eq!(connection.take(event(6), MAX_QUEUE), None);
    }

    #[tokio::test]
    async fn a_subscription_that_nobody_reads_ends() {
        let (connection, mut waiting) = Connection::new(vec!["agent.service".into()]);
        let events = subscribed(&connection, 1, 5).await;
        assert!(waiting.recv().await.unwrap().contains("watch_sessions"));
        drop(events);
        let sent: Request = serde_json::from_str(&waiting.recv().await.unwrap()).unwrap();
        assert_eq!(
            (&*sent.method, &sent.params["sub"]),
            (UNSUBSCRIBE, &json!(5))
        );
        // An answer that comes too late.
        let result = json!({"sub": 7});
        let late = ServerMessage::Result { id: 99, result };
        assert_eq!(connection.take(late, 1), Some(7));
    }

    #[tokio::test]
    async fn only_services_that_the_server_exports() {
        let (connection, mut waiting) = Connection::new(vec!["auth.service".into()]);
        let turn = contract_agent::TurnId::new("t");
        let error = connection.call(Cancel { turn }).await.unwrap_err();
        let expected = contract_agent::AgentError::NotExported("agent.service".into());
        assert_eq!(error, expected);
        assert!(waiting.try_recv().is_err(), "nothing was sent");
    }
}
