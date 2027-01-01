//! The files and the git repository of a session, for the panels of the window.
//!
//! The specification is `plans/workspace.md`. Only the user requests changes, so
//! they need no further approval. Paths in Markdown images come from the model.

use std::path::PathBuf;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
pub use contract_session::{RequestKey, SessionId, TurnId};
use futures_util::stream::BoxStream;
use serde::{Deserialize, Serialize};

/// The name of the Service in the config and in RPC.
pub const WORKSPACE_SERVICE: &str = "workspace.service";

/// The most entries of a [`Listing`].
pub const MAX_ENTRIES: usize = 2000;
/// The most bytes of a file that `read` returns.
pub const MAX_READ: usize = 1024 * 1024;
/// A whole picture, still below the RPC message limit after base64 encoding.
pub const MAX_IMAGE: usize = 8 * 1024 * 1024;
/// The most paths that `find` returns, whatever the caller asks for.
pub const MAX_FOUND: u32 = 50;
/// A diff with more lines than this has only a summary.
pub const MAX_DIFF_LINES: usize = 20_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing {
    /// Directories first, then by name.
    pub entries: Vec<Entry>,
    /// The directory has more than [`MAX_ENTRIES`].
    pub is_cut: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub kind: EntryKind,
    /// `.gitignore` leaves it out. It is still listed, so that the window can show it
    /// in another color.
    pub ignored: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileText {
    Text {
        text: String,
        /// Of the whole file, in bytes.
        size: u64,
        /// The file is longer than [`MAX_READ`], and this is its start.
        is_cut: bool,
    },
    /// Not UTF-8.
    Binary { size: u64 },
}

/// An image file for the window. Only the wire format needs base64.
pub struct FileImage(pub Vec<u8>);

impl FileImage {
    /// Check the contents, not the extension supplied by the model.
    pub fn media_type(&self) -> Option<&'static str> {
        let bytes = &self.0;
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some("image/png")
        } else if bytes.starts_with(b"\xff\xd8\xff") {
            Some("image/jpeg")
        } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            Some("image/gif")
        } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
            Some("image/webp")
        } else {
            None
        }
    }
}

impl Serialize for FileImage {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for FileImage {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let data = String::deserialize(deserializer)?;
        let bytes = STANDARD.decode(data).map_err(serde::de::Error::custom)?;
        if bytes.len() > MAX_IMAGE {
            return Err(serde::de::Error::custom("image too large"));
        }
        Ok(Self(bytes))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoStatus {
    /// The top directory of the repository. The working directory of the session can
    /// be below it.
    pub root: PathBuf,
    /// `None` when no branch is checked out.
    pub branch: Option<String>,
    /// What [`Scope::Branch`] compares with. `None` when there is nothing: then the
    /// scope cannot be used.
    pub base: Option<String>,
    /// mh made this worktree, see `create_worktree`.
    pub is_mh_worktree: bool,
}

/// Which two states of the files are compared.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// The last commit, with the files as they are now.
    Uncommitted,
    /// The place where the branch left its base, with the files as they are now.
    Branch,
    /// Before the turn, with its end. For a turn that still runs: with now.
    Turn(TurnId),
    /// Before the turn, with the files as they are now.
    SinceTurn(TurnId),
    /// [`Scope::Turn`] of the newest turn of the session that changed something.
    LastTurn,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub path: PathBuf,
    pub kind: ChangeKind,
    pub added: u32,
    pub removed: u32,
    /// The lines of a binary file cannot be counted.
    pub is_binary: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
    Renamed { from: PathBuf },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiff {
    pub path: PathBuf,
    pub hunks: Vec<Hunk>,
    /// Why there are no hunks, although the file changed.
    pub summary: Option<DiffSummary>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffSummary {
    Binary,
    /// More than [`MAX_DIFF_LINES`].
    TooLarge,
}

/// Lines that changed, with the lines around them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hunk {
    /// The first line in the old file, counted from 1, and how many lines.
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    pub lines: Vec<DiffLine>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    pub kind: LineKind,
    /// The number of the line in the old file. `None` for a line that was added.
    pub old: Option<u32>,
    pub new: Option<u32>,
    /// Without the end of the line.
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineKind {
    Context,
    Added,
    Removed,
}

/// What goes back to how it was at the start of a scope. It cannot be undone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Revert {
    File {
        scope: Scope,
        path: PathBuf,
    },
    /// One hunk of the diff of this scope.
    Hunk {
        scope: Scope,
        path: PathBuf,
        hunk: Hunk,
    },
    All {
        scope: Scope,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CommitId(pub String);

/// The files of a working directory as they were at one moment. mh keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SnapshotId(pub String);

/// The moment that the files of a working directory go back to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestorePoint {
    /// Before the turn started. A turn that changed nothing has no snapshot: then it
    /// is the first snapshot after it, which is the same.
    BeforeTurn(TurnId),
    /// What [`WorkspaceService::restore`] returned: the files as they were before
    /// that call.
    Snapshot(SnapshotId),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Branch {
    pub name: String,
    /// It is checked out in the directory that was asked about.
    pub is_current: bool,
}

/// A worktree that mh made.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Worktree {
    pub path: PathBuf,
    /// The repository that it belongs to.
    pub repo: PathBuf,
    /// The branch that was made for it.
    pub branch: String,
    /// The branch that it started from.
    pub base: String,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceError {
    #[error("there is no such {0}")]
    NotFound(String),
    /// The path is outside of the working directory, or in a directory of mh.
    #[error("{0}")]
    Denied(String),
    #[error("the directory is not in a git repository")]
    NotARepo,
    #[error("there is no `git` on the machine of the agent")]
    NoGit,
    /// The scope has no start to compare with, and why.
    #[error("{0}")]
    NoScope(String),
    /// The session runs a turn, which can change the files at any moment.
    #[error("the session is running a turn")]
    Busy,
    /// The files are not as the request expects, so nothing was changed.
    #[error("{0}")]
    Conflict(String),
    /// git refused. This is what it said.
    #[error("{0}")]
    Git(String),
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

pub type Result<T, E = WorkspaceError> = std::result::Result<T, E>;

/// A signal without content: something in the working directory changed.
pub type ChangeStream = BoxStream<'static, ()>;

#[async_trait]
pub trait WorkspaceService: Send + Sync {
    // Files. The paths are relative to the working directory of the session.
    async fn list(&self, session: SessionId, dir: PathBuf) -> Result<Listing>;
    async fn read(&self, session: SessionId, path: PathBuf) -> Result<FileText>;
    /// A PNG, JPEG, GIF or WebP file of at most [`MAX_IMAGE`] bytes. Never truncated.
    async fn read_image(&self, session: SessionId, path: PathBuf) -> Result<FileImage>;
    /// The files whose path has `query` in it, the best first. Files that `.gitignore`
    /// leaves out are not found.
    async fn find(&self, session: SessionId, query: String, limit: u32) -> Result<Vec<PathBuf>>;

    /// `None` when the working directory is not in a repository.
    async fn status(&self, session: SessionId) -> Result<Option<RepoStatus>>;
    async fn changes(&self, session: SessionId, scope: Scope) -> Result<Vec<Change>>;
    async fn diff(&self, session: SessionId, scope: Scope, path: PathBuf) -> Result<FileDiff>;
    async fn revert(&self, session: SessionId, what: Revert) -> Result<()>;
    /// Commits these paths and nothing else. It does not push.
    async fn commit(
        &self,
        session: SessionId,
        message: String,
        paths: Vec<PathBuf>,
    ) -> Result<CommitId>;
    /// Makes the files of the working directory as they were at `to`: what came
    /// later is removed, what was changed or removed is put back. What git leaves
    /// out is not touched, and neither is the conversation. Changes of the user in
    /// that time go back too.
    ///
    /// Returns a snapshot of the files as they were before this call. A second call
    /// with it takes this one back. [`WorkspaceError::Busy`] while a turn runs.
    async fn restore(&self, session: SessionId, to: RestorePoint) -> Result<SnapshotId>;

    /// After a change in the working directory there is a signal. Who gets one asks
    /// again for what is on the screen, and also after a new subscription.
    async fn watch(&self, session: SessionId) -> Result<ChangeStream>;

    // Worktrees. `repo` is a directory on the machine of the agent.
    async fn branches(&self, repo: PathBuf) -> Result<Vec<Branch>>;
    /// Makes a worktree with a new branch that starts from `base`.
    async fn create_worktree(
        &self,
        repo: PathBuf,
        base: String,
        key: RequestKey,
    ) -> Result<Worktree>;
    async fn list_worktrees(&self) -> Result<Vec<Worktree>>;
    /// Only a worktree that mh made. With changes that are not committed it needs
    /// `force`. The branch stays.
    async fn remove_worktree(&self, path: PathBuf, force: bool) -> Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_is_a_name_with_what_it_holds() {
        let json = |error: WorkspaceError| serde_json::to_string(&error).unwrap();
        assert_eq!(json(WorkspaceError::NotARepo), r#""not_a_repo""#);
        assert_eq!(json(WorkspaceError::NoGit), r#""no_git""#);
        let denied = WorkspaceError::Denied("no".into());
        assert_eq!(json(denied), r#"{"denied":"no"}"#);
        let scope: Scope = serde_json::from_str(r#"{"turn":"t"}"#).unwrap();
        assert_eq!(scope, Scope::Turn(TurnId::new("t")));
    }
}
