//! Snapshots of a working directory, in a git directory that is not the one of the
//! user. What real directories do is in `plans/milestones.md`, "影子 git 目錄的快照的結果".

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use contract_session::{SessionId, TurnId};
use contract_workspace::WorkspaceError;
use sha2::{Digest as _, Sha256};

use crate::git::Runner;

/// A directory with more files than this gets no snapshot.
pub const MAX_FILES: usize = 50_000;
/// A file that is larger than this is left out.
pub const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;

/// When in a turn a snapshot is taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moment {
    Before,
    After,
}

impl Moment {
    fn name(self) -> &'static str {
        match self {
            Self::Before => "before",
            Self::After => "after",
        }
    }
}

pub struct Snapshots {
    run: Runner,
    /// Has one git directory for each working directory.
    dir: PathBuf,
    /// The directories of mh itself. A working directory can have them inside, like
    /// the home directory does. They are in no snapshot: this very directory is one
    /// of them.
    own: Vec<PathBuf>,
    /// One snapshot of a directory at a time: they share an index.
    locks: Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>,
    /// Why a turn has no snapshot, for the user.
    problems: Mutex<HashMap<TurnId, String>>,
}

fn internal(error: impl std::fmt::Display) -> WorkspaceError {
    WorkspaceError::Internal(error.to_string())
}

/// A path as a pattern of an exclude file that fits only this path.
fn pattern(path: &str) -> String {
    let mut out = String::from("/");
    for c in path.chars() {
        if matches!(c, '\\' | '*' | '?' | '[' | ']' | '!' | '#' | ' ') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

impl Snapshots {
    pub fn new(run: Runner, dir: PathBuf, own: &[PathBuf]) -> Self {
        // The working directories have no links in their paths.
        let real = |dir: &PathBuf| std::fs::canonicalize(dir).unwrap_or_else(|_| dir.clone());
        Self {
            run,
            dir,
            own: own.iter().map(real).collect(),
            locks: Mutex::default(),
            problems: Mutex::default(),
        }
    }

    /// The git directory for the snapshots of a working directory.
    pub fn git_dir(&self, cwd: &Path) -> PathBuf {
        let hash = Sha256::digest(cwd.as_os_str().as_encoded_bytes());
        let name: String = hash
            .iter()
            .take(12)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        self.dir.join(name)
    }

    fn lock(&self, cwd: &Path) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
        locks.entry(cwd.to_path_buf()).or_default().clone()
    }

    /// The files of a directory that is in no repository, without what its
    /// `.gitignore` files leave out.
    pub async fn files(&self, cwd: &Path) -> Result<Vec<String>, WorkspaceError> {
        let dir = self.init(cwd).await?;
        // A snapshot writes more into this file. Before the first one, this is all.
        if !dir.join("info/exclude").exists() {
            self.exclude(&dir, &self.own_patterns(cwd)).await?;
        }
        let listed = self
            .run
            .shadow(&dir, cwd)
            .args([
                "ls-files",
                "--cached",
                "--others",
                "--exclude-standard",
                "-z",
            ])
            .run()
            .await?;
        Ok(listed.names())
    }

    async fn init(&self, cwd: &Path) -> Result<PathBuf, WorkspaceError> {
        let dir = self.git_dir(cwd);
        if dir.join("HEAD").exists() {
            return Ok(dir);
        }
        let make = {
            let dir = self.dir.clone();
            move || {
                use std::os::unix::fs::DirBuilderExt as _;
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(dir)
            }
        };
        tokio::task::spawn_blocking(make)
            .await
            .map_err(internal)?
            .map_err(internal)?;
        self.run
            .git(&self.dir)
            .args(["init", "--quiet", "--bare"])
            .arg(&dir)
            .run()
            .await?;
        let settings = [
            ("core.bare", "false"),
            // All new files go into one pack. Without it, the first snapshot of a
            // large directory makes one file for each file.
            ("core.bigFileThreshold", "1"),
            // Nothing here is worth a gc in the middle of a turn.
            ("gc.auto", "0"),
            ("core.untrackedCache", "true"),
            // The files go back as they were, so no line ends change on the way.
            ("core.autocrlf", "false"),
        ];
        for (key, value) in settings {
            self.run
                .git(&self.dir)
                .arg("--git-dir")
                .arg(&dir)
                .args(["config", key, value])
                .run()
                .await?;
        }
        // For a person who looks into the directory.
        let _ = std::fs::write(dir.join("mh-directory"), cwd.to_string_lossy().as_bytes());
        Ok(dir)
    }

    /// The patterns that leave out the directories of mh in this working directory.
    fn own_patterns(&self, cwd: &Path) -> String {
        let mut patterns = String::new();
        for own in &self.own {
            let inside = own.strip_prefix(cwd).ok().and_then(|path| path.to_str());
            if let Some(inside) = inside.filter(|inside| !inside.is_empty()) {
                patterns.push('\n');
                patterns.push_str(&pattern(inside));
                patterns.push('/');
            }
        }
        patterns
    }

    /// Writes what the git directory leaves out, besides what `.gitignore` says.
    async fn exclude(&self, dir: &Path, patterns: &str) -> Result<(), WorkspaceError> {
        tokio::fs::create_dir_all(dir.join("info"))
            .await
            .map_err(internal)?;
        tokio::fs::write(dir.join("info/exclude"), format!("{patterns}\n"))
            .await
            .map_err(internal)
    }

    /// Takes a snapshot of the files as they are now, and returns its tree.
    pub async fn take(&self, cwd: &Path) -> Result<String, WorkspaceError> {
        let lock = self.lock(cwd);
        let _one = lock.lock().await;
        let dir = self.init(cwd).await?;

        // What the repository of the user leaves out only for itself is in its git
        // directory, which this git does not read.
        let own = self
            .run
            .git(cwd)
            .reading()
            .args(["rev-parse", "--git-path", "info/exclude"]);
        let mut excluded = match own.output().await {
            Ok(output) if output.is_ok() => {
                let file = cwd.join(output.text());
                tokio::fs::read_to_string(file).await.unwrap_or_default()
            }
            _ => String::new(),
        };
        excluded.push_str(&self.own_patterns(cwd));
        // Before the files are listed, so that these are not even counted.
        self.exclude(&dir, &excluded).await?;
        let listed = self
            .run
            .shadow(&dir, cwd)
            .args([
                "ls-files",
                "--cached",
                "--others",
                "--exclude-standard",
                "-z",
            ])
            .slow()
            .run()
            .await?;
        let names = listed.names();
        if names.len() > MAX_FILES {
            let count = names.len();
            return Err(WorkspaceError::NoScope(format!(
                "the directory has {count} files, and a snapshot takes at most {MAX_FILES}"
            )));
        }
        // git has no setting that leaves out large files.
        let large = {
            let cwd = cwd.to_path_buf();
            tokio::task::spawn_blocking(move || {
                let is_large = |name: &&String| {
                    let size = std::fs::symlink_metadata(cwd.join(name)).map(|m| m.len());
                    size.is_ok_and(|size| size > MAX_FILE_BYTES)
                };
                names
                    .iter()
                    .filter(is_large)
                    .map(|name| pattern(name))
                    .collect::<Vec<_>>()
            })
        };
        for pattern in large.await.map_err(internal)? {
            excluded.push('\n');
            excluded.push_str(&pattern);
        }
        self.exclude(&dir, &excluded).await?;
        // A large file of an earlier snapshot leaves the index here.
        self.run
            .shadow(&dir, cwd)
            .args(["add", "--all", "--ignore-errors"])
            .slow()
            .output()
            .await?;
        let tree = self.run.shadow(&dir, cwd).arg("write-tree").run().await?;
        Ok(tree.text())
    }

    fn name(session: &SessionId, turn: &TurnId, moment: Moment) -> String {
        format!("refs/mh/{session}/{turn}/{}", moment.name())
    }

    /// Takes a snapshot for a turn and keeps it.
    pub async fn record(
        &self,
        cwd: &Path,
        session: &SessionId,
        turn: &TurnId,
        moment: Moment,
    ) -> Result<(), WorkspaceError> {
        let taken = self.take(cwd).await;
        let problems = || self.problems.lock().unwrap_or_else(PoisonError::into_inner);
        let tree = match taken {
            Ok(tree) => tree,
            Err(error) => {
                let why = match &error {
                    WorkspaceError::NoScope(why) => why.clone(),
                    other => format!("the snapshot failed: {other}"),
                };
                problems().insert(turn.clone(), why);
                return Err(error);
            }
        };
        let dir = self.git_dir(cwd);
        let name = Self::name(session, turn, moment);
        self.run
            .shadow(&dir, cwd)
            .args(["update-ref", &name, &tree])
            .run()
            .await?;
        problems().remove(turn);
        Ok(())
    }

    /// The tree of a snapshot of a turn. `None` when it has none.
    pub async fn tree(
        &self,
        cwd: &Path,
        session: &SessionId,
        turn: &TurnId,
        moment: Moment,
    ) -> Result<Option<String>, WorkspaceError> {
        let dir = self.git_dir(cwd);
        if !dir.join("HEAD").exists() {
            return Ok(None);
        }
        let name = Self::name(session, turn, moment);
        let found = self
            .run
            .shadow(&dir, cwd)
            .args(["rev-parse", "--verify", "--quiet", &name]);
        let found = found.output().await?;
        Ok(found.is_ok().then(|| found.text()))
    }

    /// Takes a snapshot of the files as they are now and keeps it for the session,
    /// so that a restore can be taken back. Returns its tree, which is its name.
    pub async fn save(&self, cwd: &Path, session: &SessionId) -> Result<String, WorkspaceError> {
        let tree = self.take(cwd).await?;
        let name = format!("refs/mh/{session}/saved/{tree}");
        let dir = self.git_dir(cwd);
        let keep = self
            .run
            .shadow(&dir, cwd)
            .args(["update-ref", &name, &tree]);
        keep.run().await?;
        Ok(tree)
    }

    /// The tree of a snapshot that [`save`](Self::save) made for this session.
    pub async fn saved(
        &self,
        cwd: &Path,
        session: &SessionId,
        id: &str,
    ) -> Result<Option<String>, WorkspaceError> {
        let dir = self.git_dir(cwd);
        // The id goes into the name of a ref.
        let is_hash = !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_hexdigit());
        if !is_hash || !dir.join("HEAD").exists() {
            return Ok(None);
        }
        let name = format!("refs/mh/{session}/saved/{id}");
        let found = self
            .run
            .shadow(&dir, cwd)
            .args(["rev-parse", "--verify", "--quiet", &name]);
        let found = found.output().await?;
        Ok(found.is_ok().then(|| found.text()))
    }

    /// The files before this turn: its own snapshot, or the first one after it. A
    /// turn without a snapshot changed nothing, so the two are the same.
    pub async fn before_or_next(
        &self,
        cwd: &Path,
        session: &SessionId,
        turn: &TurnId,
    ) -> Result<Option<String>, WorkspaceError> {
        let dir = self.git_dir(cwd);
        if !dir.join("HEAD").exists() {
            return Ok(None);
        }
        let prefix = format!("refs/mh/{session}/");
        let refs = self
            .run
            .shadow(&dir, cwd)
            .args(["for-each-ref", "--format=%(refname) %(objectname)", &prefix])
            .run()
            .await?;
        let listed = refs.text();
        // The ids of turns sort by the time they were made.
        let later = listed.lines().filter_map(|line| {
            let (name, tree) = line.split_once(' ')?;
            let of = name.strip_prefix(&prefix)?.strip_suffix("/before")?;
            (of >= turn.to_string().as_str()).then(|| (of.to_string(), tree.to_string()))
        });
        Ok(later.min().map(|(_, tree)| tree))
    }

    /// The newest turn of a session that has a snapshot from before it.
    pub async fn last_turn(
        &self,
        cwd: &Path,
        session: &SessionId,
    ) -> Result<Option<TurnId>, WorkspaceError> {
        let dir = self.git_dir(cwd);
        if !dir.join("HEAD").exists() {
            return Ok(None);
        }
        let prefix = format!("refs/mh/{session}/");
        let refs = self
            .run
            .shadow(&dir, cwd)
            .args(["for-each-ref", "--format=%(refname)", &prefix])
            .run()
            .await?;
        // The ids of turns sort by the time they were made.
        let turns = refs.text();
        let turns = turns.lines().filter_map(|name| {
            let turn = name.strip_prefix(&prefix)?.strip_suffix("/before")?;
            Some(turn.to_string())
        });
        Ok(turns.max().map(TurnId::new))
    }

    /// Why a turn has no snapshot, when something went wrong.
    pub fn problem(&self, turn: &TurnId) -> Option<String> {
        let problems = self.problems.lock().unwrap_or_else(PoisonError::into_inner);
        problems.get(turn).cloned()
    }

    /// Why the newest turn that was looked at has no snapshot.
    pub fn any_problem(&self) -> Option<String> {
        let problems = self.problems.lock().unwrap_or_else(PoisonError::into_inner);
        problems
            .iter()
            .max_by(|a, b| a.0.cmp(b.0))
            .map(|(_, why)| why.clone())
    }

    /// Forgets the snapshots of the sessions that are gone, and lets git throw away
    /// what nothing points at any more.
    pub async fn clean(&self, is_there: impl Fn(&SessionId) -> bool) {
        let Ok(dirs) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for dir in dirs.flatten().map(|entry| entry.path()) {
            if !dir.join("HEAD").exists() {
                continue;
            }
            let own = || self.run.git(&self.dir).arg("--git-dir").arg(&dir);
            let Ok(refs) = own()
                .args(["for-each-ref", "--format=%(refname)", "refs/mh/"])
                .run()
                .await
            else {
                continue;
            };
            let mut gone = String::new();
            for name in refs.text().lines() {
                let session = name
                    .strip_prefix("refs/mh/")
                    .and_then(|rest| rest.split('/').next());
                if session.is_some_and(|session| !is_there(&SessionId::new(session))) {
                    gone.push_str(&format!("delete {name}\n"));
                }
            }
            if !gone.is_empty() {
                let _ = own()
                    .args(["update-ref", "--stdin"])
                    .input(gone.into_bytes())
                    .run()
                    .await;
            }
            let _ = own()
                .args(["gc", "--quiet", "--prune=now"])
                .slow()
                .output()
                .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_a_pattern_for_itself_only() {
        assert_eq!(pattern("big.bin"), "/big.bin");
        assert_eq!(pattern("a dir/x[1]*.bin"), "/a\\ dir/x\\[1\\]\\*.bin");
        assert_eq!(pattern("#notes!"), "/\\#notes\\!");
    }
}
