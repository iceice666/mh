//! The session log, and the ids that other contracts share.
//!
//! The log is append-only. It stores the kind of an event and its JSON, so this crate
//! does not know the event types of `contract-agent`.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

/// The name of the Service in the config, in JS and in RPC.
pub const SESSION_STORE: &str = "session.store";

macro_rules! ids {
    ($($(#[$doc:meta])* $name:ident,)*) => {$(
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl $name {
            pub fn new(id: impl Into<String>) -> Self {
                Self(id.into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    )*};
}

ids! {
    SessionId,
    /// Unique over all sessions.
    TurnId,
    /// The name of an agent definition.
    AgentId,
    /// The id that the model gave to a tool call. It goes back to the model unchanged.
    ToolCallId,
    ApprovalId,
    /// A question of the agent that waits for the user.
    QuestionId,
    /// An input that waits for the turn of its session to end.
    QueuedId,
    /// Chosen by the client. A request that is sent again with the same key has no
    /// second effect.
    RequestKey,
}

impl SessionId {
    /// A new id. Ids made later sort later.
    pub fn random() -> Self {
        Self(uuid::Uuid::now_v7().to_string())
    }
}

impl TurnId {
    /// A new id. Ids made later sort later.
    pub fn random() -> Self {
        Self(uuid::Uuid::now_v7().to_string())
    }
}

impl ApprovalId {
    pub fn random() -> Self {
        Self(uuid::Uuid::new_v4().to_string())
    }
}

impl QuestionId {
    pub fn random() -> Self {
        Self(uuid::Uuid::new_v4().to_string())
    }
}

impl QueuedId {
    /// A new id. Ids made later sort later.
    pub fn random() -> Self {
        Self(uuid::Uuid::now_v7().to_string())
    }
}

/// The position of an event in the log of its session. The first event has 1, so 0
/// means "before everything".
pub type Seq = u64;

/// Milliseconds since the Unix epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Timestamp(pub u64);

impl Timestamp {
    pub fn now() -> Self {
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        Self(since.map_or(0, |d| d.as_millis() as u64))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct NewEvent {
    pub kind: String,
    pub json: serde_json::Value,
    /// What [`SessionStore::search`] finds this event by. The store does not know the
    /// kinds of the events, so the writer says which text of the event a person would
    /// look for. `None` for an event that has none.
    pub text: Option<String>,
}

/// An event that [`SessionStore::search`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub session: SessionId,
    pub seq: Seq,
    pub at: Timestamp,
    pub kind: String,
    /// A short part of the text, around the first of the words.
    pub snippet: String,
    /// The place of this event in the order of the search. The next page starts
    /// before the place of the last event of this one.
    pub place: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StoredEvent {
    pub session: SessionId,
    pub seq: Seq,
    pub at: Timestamp,
    pub kind: String,
    pub json: serde_json::Value,
}

/// The end of the log of one session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionHead {
    pub session: SessionId,
    pub last_seq: Seq,
    pub updated_at: Timestamp,
}

/// A batch was committed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Committed {
    pub session: SessionId,
    /// The `seq` of the last event of the batch.
    pub last_seq: Seq,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("session store: {0}")]
pub struct StoreError(pub String);

/// The append-only log of all sessions.
#[async_trait]
pub trait SessionStore: Send + Sync {
    /// Writes a batch in one transaction and returns it with the `seq` values.
    ///
    /// The batch is written as a whole or not at all. When the returned future is
    /// dropped, the batch can still be written, so do not take a dropped call for a
    /// failed one.
    async fn append(
        &self,
        session: &SessionId,
        events: Vec<NewEvent>,
    ) -> Result<Vec<StoredEvent>, StoreError>;

    /// Up to `limit` events after `after`, in order.
    async fn read(
        &self,
        session: &SessionId,
        after: Seq,
        limit: u32,
    ) -> Result<Vec<StoredEvent>, StoreError>;

    /// The events of these kinds in all sessions, in the order of session and `seq`.
    async fn read_kinds(&self, kinds: &[&str]) -> Result<Vec<StoredEvent>, StoreError>;

    /// The first event of this kind of every session that has one.
    async fn read_first(&self, kind: &str) -> Result<Vec<StoredEvent>, StoreError>;

    /// All sessions that have an event.
    async fn heads(&self) -> Result<Vec<SessionHead>, StoreError>;

    /// Up to `limit` events whose text has every word of `words`, in all sessions, the
    /// newest first. A word is found anywhere in a text, also inside a longer word, and
    /// upper and lower case are the same. `before` is the `place` of the last event of
    /// the page before. Words that are all empty find nothing.
    async fn search(
        &self,
        words: &str,
        before: Option<u64>,
        limit: u32,
    ) -> Result<Vec<Found>, StoreError>;

    /// Removes the whole log of a session, and its texts from the search. A session
    /// without a log is not an error. It cannot be undone.
    async fn delete(&self, session: &SessionId) -> Result<(), StoreError>;

    /// The commits from now on, in their order. A commit is announced before its
    /// `append` returns.
    ///
    /// To follow a session, call this first and read the log afterwards. The other way
    /// round misses events. A receiver that lagged reads the log again.
    fn watch(&self) -> broadcast::Receiver<Committed>;
}
