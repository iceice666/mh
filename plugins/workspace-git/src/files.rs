//! The files of a working directory: what is in a directory, what is in a file, and
//! which files have a name like this.

use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use contract_workspace::{
    Entry, EntryKind, FileImage, FileText, Listing, MAX_ENTRIES, MAX_IMAGE, MAX_READ,
    WorkspaceError,
};
use fs_confine::{Access, Confine};
use rustix::fs::{Dir, FileType};

pub fn error(error: io::Error) -> WorkspaceError {
    match error.kind() {
        io::ErrorKind::PermissionDenied => WorkspaceError::Denied(error.to_string()),
        io::ErrorKind::NotFound => WorkspaceError::NotFound("file".to_string()),
        io::ErrorKind::NotADirectory => WorkspaceError::Invalid("not a directory".to_string()),
        io::ErrorKind::InvalidData => WorkspaceError::Invalid(error.to_string()),
        _ => WorkspaceError::Internal(error.to_string()),
    }
}

/// A path of a request as text. It is relative to the working directory.
pub fn relative(path: &Path) -> Result<&str, WorkspaceError> {
    let invalid = |why: &str| WorkspaceError::Invalid(format!("{}: {why}", path.display()));
    let text = path
        .to_str()
        .ok_or_else(|| invalid("the path is not UTF-8"))?;
    if path.is_absolute() {
        return Err(invalid(
            "the path must be relative to the working directory",
        ));
    }
    Ok(if text.is_empty() { "." } else { text })
}

/// The entries of a directory, without what git leaves out: the caller marks that.
pub fn list(confine: &Confine, cwd: &Path, dir: &str) -> io::Result<Listing> {
    let opened = confine.open_dir(cwd, dir)?;
    let mut entries = Vec::new();
    for entry in Dir::new(opened)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "." || name == ".." {
            continue;
        }
        entries.push(Entry {
            name,
            kind: match entry.file_type() {
                FileType::RegularFile => EntryKind::File,
                FileType::Directory => EntryKind::Dir,
                FileType::Symlink => EntryKind::Symlink,
                _ => EntryKind::Other,
            },
            ignored: false,
        });
    }
    entries.sort_by(|a, b| {
        let is_file = |entry: &Entry| entry.kind != EntryKind::Dir;
        (is_file(a), a.name.to_lowercase(), &a.name).cmp(&(
            is_file(b),
            b.name.to_lowercase(),
            &b.name,
        ))
    });
    let is_cut = entries.len() > MAX_ENTRIES;
    entries.truncate(MAX_ENTRIES);
    Ok(Listing { entries, is_cut })
}

pub fn read(confine: &Confine, cwd: &Path, path: &str) -> io::Result<FileText> {
    let file = confine.open(cwd, path, Access::Read)?;
    let size = file.metadata()?.len();
    let mut bytes = Vec::new();
    file.take(MAX_READ as u64 + 1).read_to_end(&mut bytes)?;
    let is_cut = bytes.len() > MAX_READ;
    bytes.truncate(MAX_READ);
    // The cut can be in the middle of a character.
    let text = match String::from_utf8(bytes) {
        Ok(text) => Some(text),
        Err(error) if is_cut && error.utf8_error().error_len().is_none() => {
            let valid = error.utf8_error().valid_up_to();
            let mut bytes = error.into_bytes();
            bytes.truncate(valid);
            String::from_utf8(bytes).ok()
        }
        Err(_) => None,
    };
    // A zero byte is valid UTF-8, and no text.
    Ok(match text.filter(|text| !text.contains('\0')) {
        Some(text) => FileText::Text { text, size, is_cut },
        None => FileText::Binary { size },
    })
}

pub fn read_image(confine: &Confine, cwd: &Path, path: &str) -> io::Result<FileImage> {
    let file = confine.open(cwd, path, Access::Read)?;
    let too_large = || io::Error::new(io::ErrorKind::InvalidData, "image too large");
    if file.metadata()?.len() > MAX_IMAGE as u64 {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    file.take(MAX_IMAGE as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_IMAGE {
        return Err(too_large());
    }
    let image = FileImage(bytes);
    if image.media_type().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a supported image",
        ));
    }
    Ok(image)
}

/// The paths that have every word of `query` in them, the best first: a match in the
/// name of the file before one in a directory, then the shorter path.
pub fn find(paths: Vec<String>, query: &str, limit: usize) -> Vec<PathBuf> {
    let query = query.to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    let mut found: Vec<(bool, usize, String)> = Vec::new();
    for path in paths {
        let lower = path.to_lowercase();
        if !words.iter().all(|word| lower.contains(word)) {
            continue;
        }
        let name = lower.rsplit('/').next().unwrap_or(&lower);
        let in_name = words.iter().all(|word| name.contains(word));
        found.push((!in_name, path.len(), path));
    }
    found.sort();
    found.truncate(limit);
    found
        .into_iter()
        .map(|(_, _, path)| PathBuf::from(path))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_found_before_a_directory() {
        let paths = [
            "src/main.rs",
            "src/main/util.rs",
            "docs/Main page.md",
            "README.md",
            "a/b/main.rs",
        ];
        let paths: Vec<String> = paths.map(String::from).to_vec();
        let found = |query: &str, limit| -> Vec<String> {
            let found = find(paths.clone(), query, limit);
            found
                .iter()
                .map(|path| path.display().to_string())
                .collect()
        };
        let all = [
            "a/b/main.rs",
            "src/main.rs",
            "docs/Main page.md",
            "src/main/util.rs",
        ];
        assert_eq!(found("MAIN", 9), all);
        assert_eq!(found("main", 2), all[..2]);
        assert_eq!(found("src rs", 9), ["src/main.rs", "src/main/util.rs"]);
        assert!(found("nothing", 9).is_empty());
        assert_eq!(found("", 9).len(), 5);
    }

    #[test]
    fn files_are_read_as_text_or_not_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = std::fs::canonicalize(dir.path()).unwrap();
        let confine = Confine::new(&[]).unwrap();
        std::fs::create_dir(cwd.join("sub")).unwrap();
        std::fs::write(cwd.join("b.txt"), "héllo").unwrap();
        std::fs::write(cwd.join("A.bin"), [0, 159, 146, 150]).unwrap();
        std::fs::write(cwd.join("zero"), "a\0b").unwrap();
        // The limit falls in the middle of the last character.
        let long = format!("{}é", "x".repeat(MAX_READ - 1));
        std::fs::write(cwd.join("long"), &long).unwrap();

        let listing = list(&confine, &cwd, ".").unwrap();
        let names: Vec<&str> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["sub", "A.bin", "b.txt", "long", "zero"]);
        assert_eq!(listing.entries[0].kind, EntryKind::Dir);
        let text = |name: &str| read(&confine, &cwd, name).unwrap();
        let hello = FileText::Text {
            text: "héllo".into(),
            size: 6,
            is_cut: false,
        };
        assert_eq!(text("b.txt"), hello);
        assert_eq!(text("A.bin"), FileText::Binary { size: 4 });
        assert_eq!(text("zero"), FileText::Binary { size: 3 });
        let FileText::Text { text, size, is_cut } = text("long") else {
            panic!("not text");
        };
        assert_eq!(
            (text.len(), size, is_cut),
            (MAX_READ - 1, MAX_READ as u64 + 1, true)
        );
        let outside = read(&confine, &cwd, "../x").unwrap_err();
        assert!(matches!(
            error(outside),
            WorkspaceError::Denied(_) | WorkspaceError::NotFound(_)
        ));
        assert!(relative(Path::new("/etc/passwd")).is_err());
        assert_eq!(relative(Path::new("")).unwrap(), ".");
    }
}
