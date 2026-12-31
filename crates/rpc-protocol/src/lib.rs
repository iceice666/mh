//! What `rpc-server` and `rpc-client` share. The specification is `plans/remote.md`.

mod alive;
mod message;
mod method;
mod remote;
mod token;

use std::time::Duration;

pub use crate::alive::Alive;
pub use crate::message::{RemoteError, Request, ServerMessage, WireError, code};
pub use crate::method::{Method, Subscribed, agent, auth, jobs, terminal, ui, workspace};
pub use crate::remote::{Caller, Remote, Served, params};
pub use crate::token::TokenFile;

/// Both sides must have the same one. A change of a contract that the other side cannot
/// read needs a new version.
pub const VERSION: &str = "4";

/// Headers of the upgrade to WebSocket. The client and the server send their version,
/// and the server the names of its Services.
pub const VERSION_HEADER: &str = "mh-protocol";
pub const SERVICES_HEADER: &str = "mh-services";

/// The largest message, in bytes. The largest durable event has to fit.
pub const MAX_MESSAGE: usize = 16 * 1024 * 1024;
/// A message up to this size is still read, so that the answer can be `too_large`.
/// Anything larger ends the connection.
pub const MAX_READ: usize = 4 * MAX_MESSAGE;

/// The client sends a ping this often. The answer keeps both sides sure of each other.
pub const PING: Duration = Duration::from_secs(10);
/// A connection without a byte for this long is dead.
pub const SILENCE: Duration = Duration::from_secs(30);
/// For the connection and the handshake.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Ends a subscription. A request like all others, with the parameter `sub`.
pub const UNSUBSCRIBE: &str = "rpc.unsubscribe";
