//! What the view knows about the directories: what the Service said about each one,
//! which ones are open, and the rows that this makes.

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use contract_workspace::{EntryKind, Listing, MAX_ENTRIES, WorkspaceError};

/// What the Service said about a directory.
pub type Listed = Result<Listing, WorkspaceError>;

/// One line of the tree.
#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    Entry {
        /// From the working directory.
        path: PathBuf,
        name: String,
        kind: EntryKind,
        depth: usize,
        is_ignored: bool,
        /// Only a directory can be open.
        is_open: bool,
    },
    /// Something that the user should know about a directory, with its entries.
    Note {
        text: String,
        depth: usize,
        is_error: bool,
    },
}

/// The working directory. Every path of the tree starts there.
pub fn root() -> &'static Path {
    Path::new("")
}

#[derive(Default)]
pub struct Tree {
    dirs: HashMap<PathBuf, Listed>,
    /// The directories that the user opened. The working directory is always open.
    open: BTreeSet<PathBuf>,
    /// The file whose content the view shows.
    pub selected: Option<PathBuf>,
}

/// Whether the directory above `path` was listed and has no such entry any more.
fn is_gone(dirs: &HashMap<PathBuf, Listed>, path: &Path, is_dir: bool) -> bool {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return false;
    };
    // Without a listing, nobody knows.
    let Some(Ok(listing)) = dirs.get(parent) else {
        return false;
    };
    let is_it = |entry: &&contract_workspace::Entry| {
        OsStr::new(&entry.name) == name && (entry.kind == EntryKind::Dir) == is_dir
    };
    listing.entries.iter().find(is_it).is_none()
}

impl Tree {
    /// `None` before the first answer.
    pub fn top(&self) -> Option<&Listed> {
        self.dirs.get(root())
    }

    /// Opens a closed directory, and closes an open one. Returns whether it is open now.
    pub fn toggle(&mut self, dir: &Path) -> bool {
        if self.open.remove(dir) {
            return false;
        }
        self.open.insert(dir.to_path_buf())
    }

    /// The directories on the screen at `dir` and below it, the top one first. A
    /// directory is on the screen when it is open, and all above it too.
    pub fn shown(&self, dir: &Path) -> Vec<PathBuf> {
        let is_shown = |open: &&PathBuf| {
            let mut above = open.ancestors().take_while(|above| *above != dir);
            open.starts_with(dir) && *open != dir && above.all(|above| self.open.contains(above))
        };
        let mut shown = vec![dir.to_path_buf()];
        shown.extend(self.open.iter().filter(is_shown).cloned());
        shown
    }

    pub fn set(&mut self, dir: PathBuf, listed: Listed) {
        self.dirs.insert(dir, listed);
    }

    /// Forgets what is not there any more: a directory that was open, and the file
    /// that was selected.
    pub fn prune(&mut self) {
        let dirs = &self.dirs;
        let has_gone = |dir: &Path| dir.ancestors().any(|at| is_gone(dirs, at, true));
        self.open.retain(|dir| !has_gone(dir));
        let is_lost =
            |file: &PathBuf| is_gone(dirs, file, false) || file.parent().is_some_and(has_gone);
        if self.selected.as_ref().is_some_and(is_lost) {
            self.selected = None;
        }
        // A closed directory is listed again when the user opens it.
        let open = &self.open;
        self.dirs
            .retain(|dir, _| dir == root() || open.contains(dir));
    }

    pub fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        self.add(root(), 0, &mut rows);
        rows
    }

    fn add(&self, dir: &Path, depth: usize, rows: &mut Vec<Row>) {
        let note = |text: String, is_error: bool| Row::Note {
            text,
            depth,
            is_error,
        };
        let listing = match self.dirs.get(dir) {
            Some(Ok(listing)) => listing,
            Some(Err(error)) => return rows.push(note(error.to_string(), true)),
            // The answer is on its way.
            None => return,
        };
        // Before the entries: at their end, nobody would see it.
        if listing.is_cut {
            let text = format!("Only the first {MAX_ENTRIES} entries are shown. There are more.");
            rows.push(note(text, false));
        }
        if listing.entries.is_empty() {
            rows.push(note("Empty directory".to_string(), false));
        }
        for entry in &listing.entries {
            let path = dir.join(&entry.name);
            let is_open = entry.kind == EntryKind::Dir && self.open.contains(&path);
            rows.push(Row::Entry {
                path: path.clone(),
                name: entry.name.clone(),
                kind: entry.kind,
                depth,
                is_ignored: entry.ignored,
                is_open,
            });
            if is_open {
                self.add(&path, depth + 1, rows);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use contract_workspace::Entry;

    use super::*;

    fn listing(entries: &[(&str, EntryKind)]) -> Listed {
        let entry = |(name, kind): &(&str, EntryKind)| Entry {
            name: name.to_string(),
            kind: *kind,
            ignored: false,
        };
        Ok(Listing {
            entries: entries.iter().map(entry).collect(),
            is_cut: false,
        })
    }

    /// The rows as text: the depth as spaces, and a mark for an open directory.
    fn lines(tree: &Tree) -> Vec<String> {
        let line = |row: Row| match row {
            Row::Entry {
                name,
                depth,
                is_open,
                ..
            } => format!(
                "{}{name}{}",
                " ".repeat(depth),
                if is_open { "/" } else { "" }
            ),
            Row::Note { text, depth, .. } => format!("{}({text})", " ".repeat(depth)),
        };
        tree.rows().into_iter().map(line).collect()
    }

    fn tree() -> Tree {
        let mut tree = Tree::default();
        let top = [
            ("docs", EntryKind::Dir),
            ("src", EntryKind::Dir),
            ("a.txt", EntryKind::File),
        ];
        tree.set(root().into(), listing(&top));
        tree.toggle(Path::new("src"));
        let src = [("deep", EntryKind::Dir), ("lib.rs", EntryKind::File)];
        tree.set("src".into(), listing(&src));
        tree.toggle(Path::new("src/deep"));
        tree.set("src/deep".into(), listing(&[]));
        tree
    }

    #[test]
    fn the_rows_follow_the_open_directories() {
        let mut tree = tree();
        let all = [
            "docs",
            "src/",
            " deep/",
            "  (Empty directory)",
            " lib.rs",
            "a.txt",
        ];
        assert_eq!(lines(&tree), all);
        let paths = |shown: Vec<PathBuf>| -> Vec<String> {
            let text = |path: &PathBuf| path.to_string_lossy().into_owned();
            shown.iter().map(text).collect()
        };
        assert_eq!(paths(tree.shown(root())), ["", "src", "src/deep"]);
        assert_eq!(paths(tree.shown(Path::new("src"))), ["src", "src/deep"]);

        // What is below a closed directory is not on the screen, but stays open.
        assert!(!tree.toggle(Path::new("src")));
        assert_eq!(lines(&tree), ["docs", "src", "a.txt"]);
        assert_eq!(paths(tree.shown(root())), [""]);
        assert!(tree.toggle(Path::new("src")));
        assert_eq!(lines(&tree), all);

        // An open directory without an answer has no rows yet.
        tree.toggle(Path::new("docs"));
        assert_eq!(lines(&tree)[..2], ["docs/", "src/"]);
        tree.set("docs".into(), Err(WorkspaceError::Denied("no".into())));
        assert_eq!(lines(&tree)[..3], ["docs/", " (no)", "src/"]);
    }

    #[test]
    fn what_is_gone_is_forgotten() {
        let mut tree = tree();
        tree.selected = Some("src/lib.rs".into());
        tree.prune();
        assert_eq!(tree.selected, Some("src/lib.rs".into()));
        assert_eq!(lines(&tree).len(), 6);

        // The file went away, and its directory is still there.
        tree.set("src".into(), listing(&[("deep", EntryKind::Dir)]));
        tree.prune();
        assert_eq!(tree.selected, None);
        assert_eq!(lines(&tree)[1..3], ["src/", " deep/"]);

        // A file with the name of the directory that was open does not open.
        tree.selected = Some("a.txt".into());
        let top = [("src", EntryKind::File), ("a.txt", EntryKind::File)];
        tree.set(root().into(), listing(&top));
        tree.prune();
        assert_eq!(lines(&tree), ["src", "a.txt"]);
        assert_eq!(tree.shown(root()), [PathBuf::new()]);
        assert_eq!(tree.selected, Some("a.txt".into()));

        // An error says nothing about what is there.
        tree.set(root().into(), Err(WorkspaceError::Transport("cut".into())));
        tree.prune();
        assert_eq!(tree.selected, Some("a.txt".into()));
        assert_eq!(lines(&tree), ["(cut)"]);
    }

    #[test]
    fn a_long_directory_says_so_first() {
        let mut tree = Tree::default();
        let cut = Listing {
            entries: listing(&[("a", EntryKind::File)]).unwrap().entries,
            is_cut: true,
        };
        tree.set(root().into(), Ok(cut));
        let first = &lines(&tree)[0];
        assert!(first.contains("first 2000"), "{first}");
    }
}
