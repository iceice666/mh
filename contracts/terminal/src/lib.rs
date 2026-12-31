//! The terminals of the user on the machine of the agent.
//!
//! The specification is `plans/workspace.md`. A terminal is a shell of the user: it
//! asks for no approval, is not kept in a working directory, and the model cannot
//! reach it. It belongs to the process of the agent and not to a connection.

use std::fmt;
use std::path::PathBuf;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
pub use contract_session::RequestKey;
use futures_util::stream::BoxStream;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The name of the Service in the config and in RPC.
pub const TERMINAL_SERVICE: &str = "terminal.service";

/// The most terminals that are open at the same time.
pub const MAX_TERMINALS: usize = 16;
/// The lines that a terminal keeps after they scrolled away.
pub const SCROLLBACK: usize = 10_000;
/// The most bytes of one `write`.
pub const MAX_WRITE: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TerminalId(pub String);

impl fmt::Display for TerminalId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The cells of a terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermSize {
    pub columns: u16,
    pub lines: u16,
}

impl TermSize {
    /// The smallest and the largest size that a terminal takes.
    pub fn clamped(self) -> Self {
        Self {
            columns: self.columns.clamp(2, 1000),
            lines: self.lines.clamp(1, 500),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalInfo {
    pub id: TerminalId,
    pub cwd: PathBuf,
    pub size: TermSize,
    /// What the program says about itself, when it does.
    pub title: Option<String>,
    /// The shell has ended. The terminal stays until somebody closes it.
    pub has_exited: bool,
}

/// Bytes of a terminal: what a program wrote, or what the user typed. In JSON they are
/// base64.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Bytes(pub Vec<u8>);

impl fmt::Debug for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Bytes({})", self.0.len())
    }
}

impl From<Vec<u8>> for Bytes {
    fn from(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }
}

impl From<&str> for Bytes {
    fn from(text: &str) -> Self {
        Self(text.as_bytes().to_vec())
    }
}

impl Serialize for Bytes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let bytes = STANDARD.decode(text).map_err(serde::de::Error::custom)?;
        Ok(Self(bytes))
    }
}

/// What a subscription to a terminal delivers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TermItem {
    /// Bytes that draw the screen and the lines that scrolled away, on a terminal of
    /// this size that is new. It comes first, and again after output was lost.
    Snapshot {
        size: TermSize,
        data: Bytes,
    },
    Output(Bytes),
    /// Somebody gave the terminal another size.
    Resized(TermSize),
    /// The shell ended, with this status if it has one.
    Exited(Option<i32>),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalError {
    #[error("there is no such terminal")]
    NotFound,
    #[error("{MAX_TERMINALS} terminals are open already")]
    TooMany,
    /// The shell did not start, and why.
    #[error("{0}")]
    Spawn(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Internal(String),
    /// The connection to the server failed.
    #[error("{0}")]
    Transport(String),
    /// The server does not offer this Service to remote clients.
    #[error("the server does not export `{0}`")]
    NotExported(String),
}

pub type Result<T, E = TerminalError> = std::result::Result<T, E>;

pub type TermStream = BoxStream<'static, TermItem>;

#[async_trait]
pub trait TerminalService: Send + Sync {
    /// Opens the shell of the user in `cwd`. The same key again gives the same
    /// terminal.
    async fn open(&self, cwd: PathBuf, size: TermSize, key: RequestKey) -> Result<TerminalId>;
    async fn list(&self) -> Result<Vec<TerminalInfo>>;
    /// What the user typed. It must not be sent twice.
    async fn write(&self, terminal: TerminalId, data: Bytes) -> Result<()>;
    async fn resize(&self, terminal: TerminalId, size: TermSize) -> Result<()>;
    /// Ends the shell and forgets the terminal. One that is not there is no error.
    async fn close(&self, terminal: TerminalId) -> Result<()>;
    /// A snapshot first, then what the program writes.
    async fn subscribe(&self, terminal: TerminalId) -> Result<TermStream>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_are_base64_in_json() {
        let item = TermItem::Output(Bytes(vec![0x1b, b'[', b'H', 0xff]));
        let json = serde_json::to_string(&item).unwrap();
        assert_eq!(json, r#"{"output":"G1tI/w=="}"#);
        assert_eq!(serde_json::from_str::<TermItem>(&json).unwrap(), item);
        assert!(serde_json::from_str::<Bytes>(r#""not base64!""#).is_err());
        let size = TermSize {
            columns: 0,
            lines: 9999,
        };
        assert_eq!(
            size.clamped(),
            TermSize {
                columns: 2,
                lines: 500
            }
        );
    }
}
