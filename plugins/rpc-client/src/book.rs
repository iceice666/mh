//! The servers that the client knows, and the one that it uses.

use std::fs::{DirBuilder, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use contract_remote::{Connection, ConnectionName, Connections, ConnectionsError};
use mh_core::async_trait;
use rpc_protocol::TokenFile;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::link::Address;

/// In the config directory of the client.
pub const FILE: &str = "connections.toml";
const LONGEST_NAME: usize = 64;

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    #[serde(default, rename = "connection")]
    connections: Vec<Entry>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    url: String,
    token_file: String,
}

/// The server that the link connects to.
#[derive(Clone)]
pub struct Target {
    pub name: ConnectionName,
    pub address: Address,
}

pub struct Book {
    /// The config directory.
    dir: PathBuf,
    /// The server of the profile. It is not in the file.
    first: Connection,
    more: Mutex<Vec<Connection>>,
    /// Why the file is not used. Then it is not written either: it has something of
    /// the user that this program did not understand.
    problem: Option<String>,
    current: watch::Sender<ConnectionName>,
    targets: watch::Sender<Target>,
}

impl Book {
    /// Starts with the server of the profile. Also returns what the link follows.
    pub fn new(dir: &Path, first: Connection, address: Address) -> (Self, watch::Receiver<Target>) {
        let (more, problem) = match read(&dir.join(FILE), &first.name) {
            Ok(more) => (more, None),
            Err(problem) => {
                tracing::warn!("{problem}");
                (Vec::new(), Some(problem))
            }
        };
        let target = Target {
            name: first.name.clone(),
            address,
        };
        let (targets, followed) = watch::channel(target);
        let book = Self {
            dir: dir.to_path_buf(),
            current: watch::Sender::new(first.name.clone()),
            first,
            more: Mutex::new(more),
            problem,
            targets,
        };
        (book, followed)
    }

    fn more(&self) -> MutexGuard<'_, Vec<Connection>> {
        self.more.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn address(&self, connection: &Connection) -> Result<Address, ConnectionsError> {
        let file = connection.token_file.to_string_lossy();
        let token = TokenFile::new(Some(&file), &self.dir);
        Address::new(&connection.url, token).map_err(ConnectionsError::Invalid)
    }

    fn write(&self, connections: &[Connection]) -> Result<(), ConnectionsError> {
        if let Some(problem) = &self.problem {
            return Err(ConnectionsError::Io(problem.clone()));
        }
        let entry = |connection: &Connection| Entry {
            name: connection.name.0.clone(),
            url: connection.url.clone(),
            token_file: connection.token_file.to_string_lossy().into_owned(),
        };
        let stored = Stored {
            connections: connections.iter().map(entry).collect(),
        };
        let file = self.dir.join(FILE);
        let text = toml::to_string_pretty(&stored).map_err(io::Error::other);
        let written = text.and_then(|text| write(&file, text.as_bytes()));
        written.map_err(|error| {
            let message = format!("cannot write {}: {error}", file.display());
            ConnectionsError::Io(message)
        })
    }
}

/// The servers in the file. No file is an empty list.
fn read(file: &Path, first: &ConnectionName) -> Result<Vec<Connection>, String> {
    let unused = |why: String| format!("the servers in {} are not used: {why}", file.display());
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(unused(error.to_string())),
    };
    let stored: Stored = toml::from_str(&text).map_err(|error| unused(error.to_string()))?;
    let mut all: Vec<Connection> = Vec::new();
    for entry in stored.connections {
        let name = ConnectionName::new(entry.name);
        if name == *first || all.iter().any(|other| other.name == name) {
            return Err(unused(format!("two have the name `{name}`")));
        }
        all.push(Connection {
            name,
            url: entry.url,
            token_file: entry.token_file.into(),
        });
    }
    Ok(all)
}

/// A reader sees the old file or the new one, never a half.
fn write(file: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = file.parent().unwrap_or(Path::new("."));
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let new = dir.join(format!(".{FILE}.new"));
    let _ = std::fs::remove_file(&new);
    let mut options = OpenOptions::new();
    let mut out = options
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&new)?;
    let written = out
        .write_all(bytes)
        .and_then(|()| out.sync_all())
        .and_then(|()| std::fs::rename(&new, file));
    if written.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    written
}

fn check_name(name: &ConnectionName) -> Result<(), ConnectionsError> {
    let text = &name.0;
    let is_usable = !text.is_empty()
        && text.chars().count() <= LONGEST_NAME
        && text.trim() == text
        && !text.chars().any(char::is_control);
    match is_usable {
        true => Ok(()),
        false => Err(ConnectionsError::Invalid(format!(
            "a name has 1 to {LONGEST_NAME} characters, and no space at its ends"
        ))),
    }
}

#[async_trait]
impl Connections for Book {
    fn list(&self) -> Vec<Connection> {
        let mut all = vec![self.first.clone()];
        all.extend(self.more().iter().cloned());
        all
    }

    fn current(&self) -> watch::Receiver<ConnectionName> {
        self.current.subscribe()
    }

    async fn switch(&self, name: ConnectionName) -> Result<(), ConnectionsError> {
        let all = self.list();
        let found = all.iter().find(|connection| connection.name == name);
        let connection = found.ok_or_else(|| ConnectionsError::Unknown(name.clone()))?;
        let address = self.address(connection)?;
        // Without a token no try can work, so the server of now stays.
        let token = address.token.read();
        token.map_err(|error| ConnectionsError::Invalid(error.to_string()))?;
        let is_new = self.current.send_if_modified(|current| {
            let is_new = *current != name;
            *current = name.clone();
            is_new
        });
        if is_new {
            self.targets.send_replace(Target { name, address });
        }
        Ok(())
    }

    fn add(&self, connection: Connection) -> Result<(), ConnectionsError> {
        check_name(&connection.name)?;
        if connection.token_file.as_os_str().is_empty() {
            let message = "the file with the token of the server is missing";
            return Err(ConnectionsError::Invalid(message.to_string()));
        }
        self.address(&connection)?;
        let mut more = self.more();
        let is_known = |other: &Connection| other.name == connection.name;
        if connection.name == self.first.name || more.iter().any(is_known) {
            return Err(ConnectionsError::Exists(connection.name));
        }
        let mut all = more.clone();
        all.push(connection);
        self.write(&all)?;
        *more = all;
        Ok(())
    }

    fn remove(&self, name: &ConnectionName) -> Result<(), ConnectionsError> {
        if *name == self.first.name {
            let message = format!("`{name}` is the server of the profile");
            return Err(ConnectionsError::Refused(message));
        }
        let mut more = self.more();
        if !more.iter().any(|connection| connection.name == *name) {
            return Err(ConnectionsError::Unknown(name.clone()));
        }
        if *self.current.borrow() == *name {
            let message = format!("`{name}` is in use: switch to another server first");
            return Err(ConnectionsError::Refused(message));
        }
        let mut all = more.clone();
        all.retain(|connection| connection.name != *name);
        self.write(&all)?;
        *more = all;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book(dir: &Path) -> (Book, watch::Receiver<Target>) {
        let first = Connection {
            name: ConnectionName::default(),
            url: "ws://127.0.0.1:7400".to_string(),
            token_file: "token".into(),
        };
        let token = TokenFile::new(None, dir);
        let address = Address::new(&first.url, token).unwrap();
        Book::new(dir, first, address)
    }

    fn connection(name: &str, url: &str) -> Connection {
        Connection {
            name: ConnectionName::new(name),
            url: url.to_string(),
            token_file: format!("{name}.token").into(),
        }
    }

    #[tokio::test]
    async fn the_list_is_kept_in_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let (first, _) = book(dir.path());
        let office = connection("office", "ws://10.0.0.2:7400");
        first.add(office.clone()).unwrap();
        first.add(connection("home", "ws://[::1]:7400")).unwrap();
        let again = first.add(connection("office", "ws://10.0.0.3:1"));
        assert!(matches!(again, Err(ConnectionsError::Exists(_))));
        let taken = first.add(connection("default", "ws://10.0.0.3:1"));
        assert!(matches!(taken, Err(ConnectionsError::Exists(_))));
        for (name, url) in [("x", "wss://a:1"), ("", "ws://a:1"), (" x", "ws://a:1")] {
            let refused = first.add(connection(name, url));
            assert!(
                matches!(refused, Err(ConnectionsError::Invalid(_))),
                "{name} {url}"
            );
        }
        first.remove(&ConnectionName::new("home")).unwrap();
        let gone = first.remove(&ConnectionName::new("home"));
        assert!(matches!(gone, Err(ConnectionsError::Unknown(_))));
        let profile = first.remove(&ConnectionName::default());
        assert!(matches!(profile, Err(ConnectionsError::Refused(_))));

        // The next start knows the same servers.
        let (second, _) = book(dir.path());
        let names: Vec<_> = second.list().into_iter().map(|c| c.name.0).collect();
        assert_eq!(names, ["default", "office"]);
        assert_eq!(second.list()[1], office);
    }

    #[tokio::test]
    async fn a_switch_needs_a_token() {
        let dir = tempfile::tempdir().unwrap();
        let (book, mut targets) = book(dir.path());
        book.add(connection("office", "ws://10.0.0.2:7400"))
            .unwrap();
        let office = ConnectionName::new("office");
        let nobody = book.switch(ConnectionName::new("nobody")).await;
        assert!(matches!(nobody, Err(ConnectionsError::Unknown(_))));
        let no_token = book.switch(office.clone()).await.unwrap_err();
        assert!(no_token.to_string().contains("office.token"), "{no_token}");
        assert!(!targets.has_changed().unwrap());
        assert!(book.current().borrow().is_default());

        std::fs::write(dir.path().join("office.token"), "secret\n").unwrap();
        book.switch(office.clone()).await.unwrap();
        assert_eq!(targets.borrow_and_update().name, office);
        assert_eq!(*book.current().borrow(), office);
        // The server that is in use stays in the list.
        assert!(matches!(
            book.remove(&office),
            Err(ConnectionsError::Refused(_))
        ));
        // The same one again is no new connection.
        book.switch(office).await.unwrap();
        assert!(!targets.has_changed().unwrap());
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_read_is_not_written() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        std::fs::write(&file, "[[connection]]\nname = 1\n").unwrap();
        let (book, _) = book(dir.path());
        assert_eq!(book.list().len(), 1);
        let added = book.add(connection("office", "ws://10.0.0.2:7400"));
        assert!(matches!(added, Err(ConnectionsError::Io(_))), "{added:?}");
        assert_eq!(
            std::fs::read_to_string(file).unwrap(),
            "[[connection]]\nname = 1\n"
        );
    }
}
