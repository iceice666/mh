//! The state of the connection to a server.

use std::time::SystemTime;

use mh_core::{Event, Notification};
use tokio::sync::{mpsc, watch};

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
