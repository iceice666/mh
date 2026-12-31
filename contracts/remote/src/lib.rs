//! The connection to a server: its state, and the servers that the client knows.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use mh_core::{Event, Notification, async_trait};
use tokio::sync::{mpsc, watch};

/// The name that the user gave to a server.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConnectionName(pub String);

impl ConnectionName {
    /// The server of the profile: `url` in `[plugin.rpc-client]`.
    pub const DEFAULT: &'static str = "default";

    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    pub fn is_default(&self) -> bool {
        self.0 == Self::DEFAULT
    }
}

impl Default for ConnectionName {
    fn default() -> Self {
        Self::new(Self::DEFAULT)
    }
}

impl fmt::Display for ConnectionName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// `remote.link`: the connection to the server changed. Only profiles with a remote
/// agent have this event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkChanged {
    /// The server that this is about. After a switch it is the new one, and the
    /// first state is [`LinkState::Reconnecting`]. The handlers of that event end
    /// before the client connects to the new server.
    pub connection: ConnectionName,
    pub state: LinkState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkState {
    /// The handshake is done.
    Connected,
    /// There is no connection. `rpc-client` tries again until there is one.
    Reconnecting { since: SystemTime, error: String },
    /// The two sides speak different versions. There is no other try with this
    /// server.
    Incompatible { client: String, server: String },
}

impl Event for LinkChanged {
    const NAME: &'static str = "remote.link";
    type Mode = Notification;
}

/// `remote.watch`: a question for the state of the connection, now and later. The event
/// above only tells changes, so a plugin that starts later would miss the first one.
///
/// `rpc-client` answers. In a profile without it there is no answer. A plugin that
/// requires a Service of `rpc-client` starts after it, so its question is heard.
#[derive(Debug)]
pub struct LinkWatch {
    pub answer: mpsc::UnboundedSender<watch::Receiver<LinkChanged>>,
}

impl Event for LinkWatch {
    const NAME: &'static str = "remote.watch";
    type Mode = Notification;
}

/// `remote.services`: which Services the server of now offers. It is the list of the
/// `mh-services` header of the handshake, and it is empty while there is no connection.
///
/// This is how an optional capability is offered: a server that does not know it does
/// not list it, and a server that does not export it does not list it either. The
/// window does not show the controls of a capability that is not there.
///
/// `rpc-client` answers. In a profile without it there is no answer.
pub struct ServicesWatch {
    pub answer: mpsc::UnboundedSender<watch::Receiver<Vec<String>>>,
}

impl fmt::Debug for ServicesWatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ServicesWatch")
    }
}

impl Event for ServicesWatch {
    const NAME: &'static str = "remote.services";
    type Mode = Notification;
}

/// A server that the client knows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Connection {
    pub name: ConnectionName,
    /// `ws://host:port`
    pub url: String,
    /// Each server has its own token. A relative path starts at the config directory,
    /// and `~/` is the home directory.
    pub token_file: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ConnectionsError {
    #[error("there is no server with the name `{0}`")]
    Unknown(ConnectionName),
    #[error("there is a server with the name `{0}` already")]
    Exists(ConnectionName),
    /// The name, the address or the token cannot be used, and why.
    #[error("{0}")]
    Invalid(String),
    /// The server of the profile, or the one that is in use.
    #[error("{0}")]
    Refused(String),
    /// The list could not be written.
    #[error("{0}")]
    Io(String),
}

/// The servers that the client knows, and the one that it uses. The window shows one
/// server at a time.
///
/// Local. The list is in `connections.toml` in the config directory of the client.
#[async_trait]
pub trait Connections: Send + Sync {
    /// The server of the profile is the first one.
    fn list(&self) -> Vec<Connection>;

    fn current(&self) -> watch::Receiver<ConnectionName>;

    /// Ends the connection of now, and connects to another server. It returns before
    /// there is a connection: [`LinkChanged`] tells how that goes.
    ///
    /// For the plugins this is like a lost connection that comes back, but to another
    /// server: calls that run fail with a transport error, the list of the sessions
    /// and the contributions come again, and the subscriptions to sessions of the
    /// server of before end.
    async fn switch(&self, name: ConnectionName) -> Result<(), ConnectionsError>;

    fn add(&self, connection: Connection) -> Result<(), ConnectionsError>;

    fn remove(&self, name: &ConnectionName) -> Result<(), ConnectionsError>;
}

/// `remote.connections`: a question for the [`Connections`].
///
/// `rpc-client` answers. Plugins of the window do not require it as a Service: with an
/// agent in the same process nobody provides it, and they would wait for ever. Without
/// an answer there is nothing to switch.
pub struct ConnectionsWatch {
    pub answer: mpsc::UnboundedSender<Arc<dyn Connections>>,
}

impl fmt::Debug for ConnectionsWatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ConnectionsWatch")
    }
}

impl Event for ConnectionsWatch {
    const NAME: &'static str = "remote.connections";
    type Mode = Notification;
}
