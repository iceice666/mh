//! Gives the files with the instructions of the user to the model: `AGENTS.md` in the
//! config directory of mh, and in each directory from the top of the repository down
//! to the working directory of the session.
//!
//! They are the first message of every request, and they are read again for each one.
//! As long as the files stay the same, the start of the request stays the same, and
//! the cache of the provider goes on working.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use contract_agent::{ContextBuild, Message};
use mh_core::{Context, HandlerOpts, Intercept, Manifest, Plugin, async_trait};

/// The name of the file in each directory.
pub const FILE: &str = "AGENTS.md";
/// The most bytes of all files together that the model gets.
pub const MAX_BYTES: usize = 64 * 1024;
/// Before the handlers that add something at the end.
const PRIORITY: i32 = -1000;

pub struct AgentInstructions {
    config: PathBuf,
}

impl AgentInstructions {
    /// `config` is the config directory of mh.
    pub fn new(config: PathBuf) -> Self {
        Self { config }
    }
}

/// The directories from the top of the repository to `cwd`, the top first. Without a
/// repository it is `cwd` alone: what is above it has nothing to do with the project.
fn levels(cwd: &Path) -> Vec<&Path> {
    let top = cwd.ancestors().position(|dir| dir.join(".git").exists());
    let mut levels: Vec<&Path> = cwd.ancestors().take(top.map_or(1, |top| top + 1)).collect();
    levels.reverse();
    levels
}

/// The text for the model, or nothing when there is no file with something in it.
fn read(config: &Path, cwd: &Path) -> Option<String> {
    let mut text = String::new();
    let mut is_cut = false;
    let dirs = std::iter::once(config).chain(levels(cwd));
    for file in dirs.map(|dir| dir.join(FILE)) {
        // A file that is not there or cannot be read is like an empty one.
        let Ok(bytes) = std::fs::read(&file) else {
            continue;
        };
        let content = String::from_utf8_lossy(&bytes);
        let content = content.trim();
        if content.is_empty() {
            continue;
        }
        let left = MAX_BYTES.saturating_sub(text.len());
        let mut end = content.len().min(left);
        while !content.is_char_boundary(end) {
            end -= 1;
        }
        is_cut |= end < content.len();
        if end > 0 {
            let _ = write!(text, "\n\n# From {}\n\n{}", file.display(), &content[..end]);
        }
    }
    if text.is_empty() {
        return None;
    }
    let mut all = String::from(
        "These are the instructions of the user for this project. Follow them in all \
         that you do here. A file further down is nearer to the work, and counts more.",
    );
    all.push_str(&text);
    if is_cut {
        let kb = MAX_BYTES / 1024;
        let _ = write!(
            all,
            "\n\n[The instructions are longer than {kb} KB. The rest is left out.]"
        );
    }
    Some(all)
}

#[async_trait]
impl Plugin for AgentInstructions {
    fn manifest(&self) -> Manifest {
        Manifest::new("agent-instructions")
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let config = self.config.clone();
        let opts = HandlerOpts {
            priority: PRIORITY,
            ..HandlerOpts::default()
        };
        ctx.on_with::<ContextBuild>(opts, move |mut event: ContextBuild| {
            let config = config.clone();
            async move {
                let cwd = event.cwd.clone();
                let text = tokio::task::spawn_blocking(move || read(&config, &cwd)).await?;
                if let Some(text) = text {
                    event.messages.insert(0, Message::user(text));
                }
                Ok(Intercept::Continue(event))
            }
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_files_from_the_top_of_the_repository_down() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let write = |name: &str, content: &str| {
            let file = root.join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, content).unwrap();
        };
        write("config/AGENTS.md", "Always answer in short sentences.\n");
        write("AGENTS.md", "This one is above the repository.\n");
        write("repo/.git/HEAD", "ref: refs/heads/main\n");
        write("repo/AGENTS.md", "Run the tests with `make test`.\n");
        write("repo/app/AGENTS.md", "  \n");
        write("repo/app/src/AGENTS.md", "The files here are generated.\n");
        write("repo/other/AGENTS.md", "Not on the way.\n");
        write("plain/AGENTS.md", "No repository here.\n");
        write("plain/deep/x", "");

        let config = root.join("config");
        let text = read(&config, &root.join("repo/app/src")).unwrap();
        let order = ["short sentences", "make test", "are generated"];
        let places: Vec<_> = order.map(|part| text.find(part).unwrap()).to_vec();
        assert!(places.is_sorted(), "{text}");
        assert!(!text.contains("above the repository") && !text.contains("Not on the way"));
        // An empty file has no heading.
        assert_eq!(text.matches("# From ").count(), 3);
        let heading = format!("# From {}", root.join("repo/AGENTS.md").display());
        assert!(text.contains(&heading), "{text}");
        // The same files give the same text: the cache of the provider needs that.
        assert_eq!(read(&config, &root.join("repo/app/src")).unwrap(), text);

        // Without a repository only the directory itself counts.
        let plain = read(&config, &root.join("plain/deep")).unwrap();
        assert!(plain.contains("short sentences") && !plain.contains("No repository here"));
        let plain = read(&config, &root.join("plain")).unwrap();
        assert!(plain.contains("No repository here"));
        // Nothing to say is no message at all.
        assert_eq!(read(&root.join("nothing"), &root.join("plain/deep")), None);
    }

    #[test]
    fn long_instructions_are_cut() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("work");
        std::fs::create_dir_all(&cwd).unwrap();
        // The cut is not in the middle of a character.
        let long = "é".repeat(MAX_BYTES);
        std::fs::write(cwd.join(FILE), &long).unwrap();
        std::fs::write(dir.path().join(FILE), "first").unwrap();
        let text = read(dir.path(), &cwd).unwrap();
        assert!(text.len() < MAX_BYTES + 1024, "{}", text.len());
        assert!(text.contains("first") && text.ends_with("The rest is left out.]"));
    }
}
