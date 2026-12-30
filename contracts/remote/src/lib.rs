//! The state of the connection to a server.

use std::time::SystemTime;

use mh_core::{Event, Notification};

/// `remote.link`: the connection to the server changed. Only profiles with a remote
/// agent have this event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkChanged {
    /// The handshake is done.
    Connected,
    /// There is no connection. `rpc-client` tries again until there is one.
    Reconnecting { since: SystemTime, error: String },
    /// The two sides speak different versions. There is no other try.
    Incompatible { client: String, server: String },
}

impl Event for LinkChanged {
    const NAME: &'static str = "remote.link";
    type Mode = Notification;
}
