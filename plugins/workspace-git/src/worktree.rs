//! The worktrees that mh made. They are in a file, because git does not say who made a
//! worktree or which branch it started from.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use contract_session::RequestKey;
use contract_workspace::Worktree;
use serde::{Deserialize, Serialize};

const FILE: &str = "worktrees.json";

#[derive(Clone, Serialize, Deserialize)]
pub struct Made {
    #[serde(flatten)]
    pub worktree: Worktree,
    /// Of the request that made it.
    pub key: RequestKey,
}

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    worktrees: Vec<Made>,
}

pub struct Worktrees {
    file: PathBuf,
    /// Where new worktrees go: one directory for each repository.
    pub dir: PathBuf,
    made: Mutex<Vec<Made>>,
}

impl Worktrees {
    pub fn load(data: &Path, dir: PathBuf) -> anyhow::Result<Self> {
        let file = data.join(FILE);
        let stored = match std::fs::read(&file) {
            Ok(bytes) => serde_json::from_slice::<Stored>(&bytes)
                .map_err(|e| anyhow::anyhow!("cannot read {}: {e}", file.display()))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Stored::default(),
            Err(error) => anyhow::bail!("cannot read {}: {error}", file.display()),
        };
        Ok(Self {
            file,
            dir,
            made: Mutex::new(stored.worktrees),
        })
    }

    fn made(&self) -> MutexGuard<'_, Vec<Made>> {
        self.made.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Those that are still there. A directory that the user removed by hand is not.
    pub fn list(&self) -> Vec<Worktree> {
        let made = self.made();
        let there = made.iter().filter(|made| made.worktree.path.is_dir());
        there.map(|made| made.worktree.clone()).collect()
    }

    pub fn for_key(&self, key: &RequestKey) -> Option<Made> {
        self.made().iter().find(|made| made.key == *key).cloned()
    }

    pub fn at(&self, path: &Path) -> Option<Worktree> {
        let made = self.made();
        let found = made.iter().find(|made| made.worktree.path == path);
        found.map(|made| made.worktree.clone())
    }

    pub fn add(&self, worktree: Worktree, key: RequestKey) -> io::Result<()> {
        let mut made = self.made();
        made.push(Made { worktree, key });
        self.write(&made)
    }

    pub fn forget(&self, path: &Path) -> io::Result<()> {
        let mut made = self.made();
        made.retain(|made| made.worktree.path != path);
        self.write(&made)
    }

    /// A reader sees the old file or the new one, never a half.
    fn write(&self, made: &[Made]) -> io::Result<()> {
        let stored = Stored {
            worktrees: made.to_vec(),
        };
        let bytes = serde_json::to_vec_pretty(&stored).map_err(io::Error::other)?;
        let dir = self.file.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir)?;
        let new = dir.join(format!(".{FILE}.new"));
        std::fs::write(&new, bytes)?;
        std::fs::rename(&new, &self.file)
    }
}
