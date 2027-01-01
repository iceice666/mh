//! The files that a profile comes from.
//!
//! Every key and value keeps its position. The positions of all files share one number
//! line, so after a merge a position alone still tells the file.

use std::fmt;
use std::ops::Range;

use toml::Spanned;
use toml::de::{DeArray, DeTable, DeValue};

/// A mistake in a profile, and where it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigError {
    pub file: String,
    pub line: usize,
    pub column: usize,
    pub message: String,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            file,
            line,
            column,
            message,
        } = self;
        write!(f, "{file}:{line}:{column}: {message}")
    }
}

impl std::error::Error for ConfigError {}

/// The text of the files that were read.
#[derive(Debug, Default)]
pub struct Sources {
    files: Vec<File>,
}

#[derive(Debug)]
struct File {
    name: String,
    text: String,
    /// Where this file starts on the shared number line.
    start: usize,
}

impl Sources {
    /// Reopen the local layer, not an inherited block or the display name of a
    /// draft. Check the same bytes we parsed, even across an editor rename.
    pub(crate) fn trusted_local(&self, dir: &std::path::Path) -> bool {
        use rustix::fs::{Mode, OFlags, open, openat};
        use std::io::Read;
        use std::os::unix::fs::MetadataExt;
        let Some(main) = self.files.first() else {
            return false;
        };
        let path = std::path::Path::new(&main.name);
        if !dir.is_absolute() || path.parent() != Some(dir) {
            return false;
        }
        let Some(name) = path.file_name() else {
            return false;
        };
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
        let Ok(root) = open(dir, flags | OFlags::DIRECTORY, Mode::empty()) else {
            return false;
        };
        let root = std::fs::File::from(root);
        let owned = |meta: &std::fs::Metadata| {
            meta.uid() == rustix::process::geteuid().as_raw() && meta.mode() & 0o022 == 0
        };
        if !root.metadata().is_ok_and(|m| owned(&m)) {
            return false;
        }
        let Ok(file) = openat(&root, name, flags, Mode::empty()) else {
            return false;
        };
        let file = std::fs::File::from(file);
        let mut text = String::new();
        file.metadata()
            .is_ok_and(|m| m.is_file() && owned(&m) && m.nlink() == 1)
            && file
                .take(main.text.len() as u64 + 1)
                .read_to_string(&mut text)
                .is_ok()
            && text == main.text
    }

    pub(crate) fn add(&mut self, name: impl Into<String>, text: impl Into<String>) -> usize {
        let start = self.files.last().map_or(0, |f| f.start + f.text.len() + 1);
        self.files.push(File {
            name: name.into(),
            text: text.into(),
            start,
        });
        self.files.len() - 1
    }

    pub(crate) fn error(&self, position: usize, message: impl Into<String>) -> ConfigError {
        let file = self.files.iter().rev().find(|f| f.start <= position);
        let file = file.expect("the first file starts at 0");
        let end = (position - file.start).min(file.text.len());
        let before = &file.text.as_bytes()[..end];
        let line_start = before
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |i| i + 1);
        ConfigError {
            file: file.name.clone(),
            line: before.iter().filter(|b| **b == b'\n').count() + 1,
            column: String::from_utf8_lossy(&before[line_start..])
                .chars()
                .count()
                + 1,
            message: message.into(),
        }
    }

    pub(crate) fn parse(&self, index: usize) -> Result<Spanned<DeTable<'_>>, ConfigError> {
        let file = &self.files[index];
        match DeTable::parse(&file.text) {
            Ok(table) => Ok(shift_table(table, file.start)),
            Err(e) => {
                let at = e.span().map_or(0, |span| span.start);
                Err(self.error(file.start + at, e.message()))
            }
        }
    }
}

fn shift(span: Range<usize>, by: usize) -> Range<usize> {
    span.start + by..span.end + by
}

fn shift_table(table: Spanned<DeTable<'_>>, by: usize) -> Spanned<DeTable<'_>> {
    let span = shift(table.span(), by);
    let mut out = DeTable::new();
    for (key, value) in table.into_inner() {
        let key = Spanned::new(shift(key.span(), by), key.into_inner());
        out.insert(key, shift_value(value, by));
    }
    Spanned::new(span, out)
}

fn shift_value(value: Spanned<DeValue<'_>>, by: usize) -> Spanned<DeValue<'_>> {
    let span = shift(value.span(), by);
    let inner = match value.into_inner() {
        DeValue::Table(table) => {
            DeValue::Table(shift_table(Spanned::new(0..0, table), by).into_inner())
        }
        DeValue::Array(array) => {
            let mut out = DeArray::new();
            for item in array.iter().cloned() {
                out.push(shift_value(item, by));
            }
            DeValue::Array(out)
        }
        other => other,
    };
    Spanned::new(span, inner)
}

/// Lays `over` on `base`. Two tables are merged key by key. Anything else, arrays too,
/// is replaced as a whole.
pub(crate) fn merge<'a>(base: &mut DeTable<'a>, over: DeTable<'a>) {
    for (key, value) in over {
        let name = key.get_ref().to_string();
        let old = base.remove_entry(name.as_str()).map(|(_, old)| old);
        let span = value.span();
        let merged = match (old.map(Spanned::into_inner), value.into_inner()) {
            (Some(DeValue::Table(mut old)), DeValue::Table(new)) => {
                merge(&mut old, new);
                DeValue::Table(old)
            }
            (_, new) => new,
        };
        // A merged table counts as written where the user wrote theirs.
        base.insert(key, Spanned::new(span, merged));
    }
}
