//! Subscriptions that go on after a lost connection.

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

    fn took(&mut self, _: &Self::Item) {}

    /// When the error says that the server does not have this position: goes back to
    /// the start, and returns what the subscriber has to know about that.
    fn reset(&mut self, _: &<Self::Method as Method>::Error) -> Option<Self::Item> {
        None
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

    fn took(&mut self, item: &SessionItem) {
        if let SessionItem::Durable { seq, .. } = item {
            self.after = Some(*seq);
        }
    }

    fn reset(&mut self, error: &AgentError) -> Option<SessionItem> {
        let is_ahead = matches!(error, AgentError::CursorAhead);
        let after = if is_ahead { self.after.take() } else { None };
        after.map(|_| SessionItem::Reset)
    }
}

/// It has no position: each subscription begins with everything.
pub struct Sessions;

impl Source for Sessions {
    type Item = SessionListItem;
    type Method = WatchSessions;

    fn request(&self) -> WatchSessions {
        WatchSessions {}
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
    };
    let next = |mut follow: Follow<S>| async move {
        let item = follow.next().await?;
        Some((item, follow))
    };
    Ok(stream::unfold(follow, next).boxed())
}

struct Follow<S> {
    link: Arc<Link>,
    source: S,
    /// `None` between two subscriptions.
    events: Option<Events>,
}

impl<S: Source> Follow<S> {
    async fn next(&mut self) -> Option<S::Item> {
        loop {
            let Some(events) = &mut self.events else {
                match self.again().await? {
                    Some(item) => return Some(item),
                    None => continue,
                }
            };
            match events.next().await {
                Some(Item::Event(value, _)) => match serde_json::from_value(value) {
                    Ok(item) => {
                        self.source.took(&item);
                        return Some(item);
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
