//! Small files that only the user can read.

use std::fs::DirBuilder;
use std::io::{self, ErrorKind, Write as _};
use std::os::unix::fs::DirBuilderExt as _;
use std::path::Path;

use tempfile::NamedTempFile;

/// A file with all of `text` next to `path`. The mode of these files is 0600.
fn staged(path: &Path, text: &str) -> io::Result<NamedTempFile> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut file = NamedTempFile::new_in(dir)?;
    file.write_all(text.as_bytes())?;
    file.as_file().sync_all()?;
    Ok(file)
}

/// Replaces the file. Nobody ever sees a part of it.
pub fn write_private(path: &Path, text: &str) -> io::Result<()> {
    staged(path, text)?.persist(path)?;
    Ok(())
}

/// The text of a file, or `None` when it is not there.
pub fn read(path: &Path) -> io::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text.trim().to_string()).filter(|text| !text.is_empty())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// For a file that never changes once it is there. When two processes make it at the
/// same time, both get the text of the first one.
pub fn read_or_create(path: &Path, new: impl FnOnce() -> String) -> io::Result<String> {
    if let Some(text) = read(path)? {
        return Ok(text);
    }
    // This can be the first thing that mh writes on this machine.
    if let Some(dir) = path.parent() {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    let text = new();
    match staged(path, &text)?.persist_noclobber(path) {
        Ok(_) => Ok(text),
        Err(error) if error.error.kind() == ErrorKind::AlreadyExists => {
            let empty = || io::Error::new(ErrorKind::InvalidData, "the file is empty");
            read(path)?.ok_or_else(empty)
        }
        Err(error) => Err(error.error),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn the_first_text_stays() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("id");
        assert_eq!(read_or_create(&path, || "a".into()).unwrap(), "a");
        assert_eq!(read_or_create(&path, || "b".into()).unwrap(), "a");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        // Nothing is left of the staged file.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
