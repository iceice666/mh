//! The rules that the user keeps for all sessions of a directory. They are in a file on
//! the machine of the agent, because no session log outlives its session.

use std::fs::{DirBuilder, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use contract_agent::{Rule, RuleId, StoredRule};
use serde::{Deserialize, Serialize};

const FILE: &str = "rules.json";

pub struct Rules {
    file: PathBuf,
    /// Held during a change and its write, so that the file is never older than this.
    rules: Mutex<Vec<StoredRule>>,
}

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    rules: Vec<StoredRule>,
}

impl Rules {
    /// Reads the file in the data directory. A file that cannot be read is an error:
    /// to go on without it would forget the rules with the next write.
    pub fn load(dir: &Path) -> anyhow::Result<Self> {
        let file = dir.join(FILE);
        let stored = match std::fs::read(&file) {
            Ok(bytes) => serde_json::from_slice::<Stored>(&bytes)
                .map_err(|e| anyhow::anyhow!("cannot read {}: {e}", file.display()))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Stored::default(),
            Err(error) => anyhow::bail!("cannot read {}: {error}", file.display()),
        };
        Ok(Self {
            file,
            rules: Mutex::new(stored.rules),
        })
    }

    fn rules(&self) -> MutexGuard<'_, Vec<StoredRule>> {
        self.rules.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The rules of a directory. `None` gives the rules of every directory.
    pub fn list(&self, dir: Option<&Path>) -> Vec<StoredRule> {
        let rules = self.rules();
        let of_dir = rules
            .iter()
            .filter(|rule| dir.is_none_or(|d| rule.dir == d));
        of_dir.cloned().collect()
    }

    /// What the sessions of a directory are allowed.
    pub fn of(&self, dir: &Path) -> Vec<Rule> {
        let rules = self.rules();
        let of_dir = rules.iter().filter(|stored| stored.dir == dir);
        of_dir.map(|stored| stored.rule.clone()).collect()
    }

    /// Keeps a rule. Blocks on the disk.
    pub fn add(&self, dir: &Path, rule: Rule) -> io::Result<()> {
        let mut rules = self.rules();
        if rules.iter().any(|r| r.dir == dir && r.rule == rule) {
            return Ok(());
        }
        let mut next = rules.clone();
        next.push(StoredRule {
            id: RuleId(uuid::Uuid::new_v4().to_string()),
            dir: dir.to_path_buf(),
            rule,
        });
        self.write(&next)?;
        *rules = next;
        Ok(())
    }

    /// Removes a rule. One that is not there is no error. Blocks on the disk.
    pub fn remove(&self, id: &RuleId) -> io::Result<()> {
        let mut rules = self.rules();
        if !rules.iter().any(|rule| rule.id == *id) {
            return Ok(());
        }
        let next: Vec<StoredRule> = rules.iter().filter(|r| r.id != *id).cloned().collect();
        self.write(&next)?;
        *rules = next;
        Ok(())
    }

    /// A reader sees the old file or the new one, never a half.
    fn write(&self, rules: &[StoredRule]) -> io::Result<()> {
        let dir = self.file.parent().unwrap_or(Path::new("."));
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        let new = dir.join(format!(".{FILE}.new"));
        let _ = std::fs::remove_file(&new);
        let stored = Stored {
            rules: rules.to_vec(),
        };
        let bytes = serde_json::to_vec_pretty(&stored).map_err(io::Error::other)?;
        let mut options = OpenOptions::new();
        let mut file = options
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&new)?;
        let written = file
            .write_all(&bytes)
            .and_then(|()| file.sync_all())
            .and_then(|()| std::fs::rename(&new, &self.file));
        if written.is_err() {
            let _ = std::fs::remove_file(&new);
        }
        written
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn rule(prefix: &str) -> Rule {
        Rule {
            tool: "shell".into(),
            prefix: Some(prefix.into()),
        }
    }

    #[test]
    fn rules_are_kept_for_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let (a, b) = (Path::new("/a"), Path::new("/b"));
        let rules = Rules::load(&data).unwrap();
        assert!(rules.list(None).is_empty());
        rules.add(a, rule("cargo test")).unwrap();
        rules.add(a, rule("cargo test")).unwrap();
        rules.add(b, rule("ls")).unwrap();
        assert_eq!(rules.of(a), [rule("cargo test")]);
        assert_eq!(rules.list(None).len(), 2);
        let mode = std::fs::metadata(data.join(FILE)).unwrap().permissions();
        assert_eq!(mode.mode() & 0o777, 0o600);

        // After a restart they are still there, and one can be removed.
        let rules = Rules::load(&data).unwrap();
        let of_b = rules.list(Some(b));
        assert_eq!(of_b.len(), 1);
        rules.remove(&of_b[0].id).unwrap();
        rules.remove(&of_b[0].id).unwrap();
        let rules = Rules::load(&data).unwrap();
        assert!(rules.of(b).is_empty());
        assert_eq!(rules.of(a), [rule("cargo test")]);
        assert_eq!(std::fs::read_dir(&data).unwrap().count(), 1);

        // A broken file is not taken for an empty one.
        std::fs::write(data.join(FILE), "{").unwrap();
        assert!(Rules::load(&data).is_err());
    }
}
