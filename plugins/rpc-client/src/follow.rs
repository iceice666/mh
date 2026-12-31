//! Subscriptions that go on after a lost connection.

use std::collections::{HashSet, VecDeque};
use std::marker::PhantomData;
use std::sync::Arc;
use std::time::Duration;

use contract_agent::{AgentError, Seq, SessionId, SessionItem, SessionListItem};
use contract_ui::Contribution;
use futures_util::StreamExt as _;
use futures_util::stream::{self, BoxStream};
use rpc_protocol::agent::{Subscribe, WatchSessions};
use rpc_protocol::{Method, RemoteError as _, Subscribed, code, ui};
use serde::de::DeserializeOwned;

use crate::connection::{Events, Item};
use crate::link::Link;

/// The wait after a subscription that ended although the connection is there.
const WAIT: Duration = Duration::from_secs(1);

/// What is subscribed, and how far it got.
pub trait Source: Send + 'static {
    type Item: DeserializeOwned + Send + 'static;
    type Method: Method<Output = Subscribed>;

    /// The request for everything that is still missing.
    fn request(&self) -> Self::Method;

    /// Sees each item before the subscriber gets it. Returns what the subscriber has
    /// to get first.
    fn took(&mut self, _: &Self::Item) -> Vec<Self::Item> {
        Vec::new()
    }

    /// The subscription was made again, on this server or on another one.
    fn again(&mut self) {}

    /// When the error says that the server does not have this position: goes back to
    /// the start, and returns what the subscriber has to know about that.
    fn reset(&mut self, _: &<Self::Method as Method>::Error) -> Option<Self::Item> {
        None
    }

    /// Whether the stream is over when the Service of the server ends it. If not, the
    /// subscription is made again.
    fn ends_with_the_server(&self) -> bool {
        false
    }
}

pub struct Session {
    pub session: SessionId,
    pub after: Option<Seq>,
}

impl Source for Session {
    type Item = SessionItem;
    type Method = Subscribe;

    fn request(&self) -> Subscribe {
        Subscribe {
            session: self.session.clone(),
            after: self.after,
        }
    }

    fn took(&mut self, item: &SessionItem) -> Vec<SessionItem> {
        if let SessionItem::Durable { seq, .. } = item {
            self.after = Some(*seq);
        }
        Vec::new()
    }

    fn reset(&mut self, error: &AgentError) -> Option<SessionItem> {
        let is_ahead = matches!(error, AgentError::CursorAhead);
        let after = if is_ahead { self.after.take() } else { None };
        after.map(|_| SessionItem::Reset)
    }
}

/// It has no position: each subscription begins with everything.
///
/// A snapshot has no mark at its start. So a subscriber cannot know which of its
/// sessions the snapshot of a later subscription does not have: they could be deleted,
/// or belong to the server of before. This tells it.
#[derive(Default)]
pub struct Sessions {
    /// The sessions that the subscriber has.
    known: HashSet<SessionId>,
    /// The sessions of the first snapshot of a subscription that is not the first one.
    arriving: Option<HashSet<SessionId>>,
}

impl Source for Sessions {
    type Item = SessionListItem;
    type Method = WatchSessions;

    fn request(&self) -> WatchSessions {
        WatchSessions {}
    }

    fn took(&mut self, item: &SessionListItem) -> Vec<SessionListItem> {
        match item {
            SessionListItem::Session(session) => {
                self.known.insert(session.id.clone());
                if let Some(arriving) = &mut self.arriving {
                    arriving.insert(session.id.clone());
                }
            }
            SessionListItem::Removed(session) => drop(self.known.remove(session)),
            SessionListItem::SnapshotEnd => {
                if let Some(arrived) = self.arriving.take() {
                    let before = std::mem::replace(&mut self.known, arrived);
                    let gone = before.into_iter().filter(|id| !self.known.contains(id));
                    return gone.map(SessionListItem::Removed).collect();
                }
            }
        }
        Vec::new()
    }

    fn again(&mut self) {
        self.arriving = Some(HashSet::new());
    }
}

/// Each item has everything, so there is no position either.
pub struct Feed;

impl Source for Feed {
    type Item = Vec<Contribution>;
    type Method = ui::Subscribe;

    fn request(&self) -> ui::Subscribe {
        ui::Subscribe {}
    }
}

/// A subscription of a Service that `rpc_protocol::remote_service!` wrote. It has no
/// position: each subscription begins with everything that the subscriber has to know.
pub struct Plain<M, T>(pub M, pub PhantomData<fn() -> T>);

impl<M, T> Source for Plain<M, T>
where
    M: Method<Output = Subscribed> + Clone + Send + 'static,
    T: DeserializeOwned + Send + 'static,
{
    type Item = T;
    type Method = M;

    fn request(&self) -> M {
        self.0.clone()
    }

    /// The shell of a terminal ended, for example. Nothing comes after that.
    fn ends_with_the_server(&self) -> bool {
        true
    }
}

/// The first subscription can fail. After that, only the end of the plugin, or an error
/// that stays, ends the stream.
pub async fn follow<S: Source>(
    link: Arc<Link>,
    source: S,
) -> Result<BoxStream<'static, S::Item>, <S::Method as Method>::Error> {
    let connection = link.connection();
    let connection = connection.map_err(<S::Method as Method>::Error::transport)?;
    let events = connection.subscribe(source.request()).await?;
    let follow = Follow {
        link,
        source,
        events: Some(events),
        ready: VecDeque::new(),
    };
    let next = |mut follow: Follow<S>| async move {
        let item = follow.next().await?;
        Some((item, follow))
    };
    Ok(stream::unfold(follow, next).boxed())
}

struct Follow<S: Source> {
    link: Arc<Link>,
    source: S,
    /// `None` between two subscriptions.
    events: Option<Events>,
    /// What the subscriber gets next.
    ready: VecDeque<S::Item>,
}

impl<S: Source> Follow<S> {
    async fn next(&mut self) -> Option<S::Item> {
        loop {
            if let Some(item) = self.ready.pop_front() {
                return Some(item);
            }
            let Some(events) = &mut self.events else {
                match self.again().await? {
                    Some(item) => return Some(item),
                    None => continue,
                }
            };
            match events.next().await {
                Some(Item::Event(value, _)) => match serde_json::from_value(value) {
                    Ok(item) => {
                        self.ready.extend(self.source.took(&item));
                        self.ready.push_back(item);
                    }
                    Err(error) => {
                        tracing::error!(%error, "an event of the server has another form");
                        return None;
                    }
                },
                Some(Item::End(end)) if end == code::TOO_LARGE => {
                    tracing::error!("the server has an event that is too large to send");
                    return None;
                }
                Some(Item::End(_)) if self.source.ends_with_the_server() => return None,
                Some(Item::End(_)) => {
                    self.events = None;
                    tokio::time::sleep(WAIT).await;
                }
                None => self.events = None,
            }
        }
    }

    /// Subscribes again when there is a connection. `None` ends the stream.
    async fn again(&mut self) -> Option<Option<S::Item>> {
        let connection = self.link.up().await?;
        match connection.subscribe(self.source.request()).await {
            Ok(events) => {
                self.events = Some(events);
                self.source.again();
                Some(None)
            }
            Err(error) if error.is_transport() => {
                tokio::time::sleep(WAIT).await;
                Some(None)
            }
            Err(error) => match self.source.reset(&error) {
                Some(item) => {
                    tracing::warn!("the server knows less than before");
                    Some(Some(item))
                }
                None => {
                    tracing::error!(%error, "a subscription cannot go on");
                    None
                }
            },
        }
    }
}
