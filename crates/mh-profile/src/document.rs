use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use crate::profile::no_position;
use crate::{ConfigError, Profiles};

/// The editable layer of one profile, also used to detect intervening edits.
#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    pub name: String,
    pub path: PathBuf,
    pub text: String,
    pub source: String,
    pub readonly: bool,
}

impl Profiles {
    /// The editor starts a built-in profile with a minimal local override.
    pub fn document(&self, name: &str) -> Result<Document, ConfigError> {
        let path = self.path(name)?;
        let error = |e| {
            no_position(
                path.display().to_string(),
                format!("cannot open profile: {e}"),
            )
        };
        let metadata = match fs::symlink_metadata(&path) {
            Ok(meta) => Some(meta),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(error(e)),
        };
        let (text, source) = if let Some(meta) = metadata {
            let source = if in_store(&path) {
                "Home Manager / Nix"
            } else if meta.is_symlink() {
                "Symbolic link"
            } else if meta.permissions().readonly() {
                "Read-only"
            } else {
                "Local"
            };
            (fs::read_to_string(&path).map_err(error)?, source)
        } else {
            self.builtin_or_error(name)?;
            let text = format!("[profile]\nextends = {}\n", toml_edit::Value::from(name));
            let source = if in_store(&self.dir) {
                "Home Manager / Nix"
            } else {
                "Built-in"
            };
            (text, source)
        };
        Ok(Document {
            name: name.to_owned(),
            path,
            text,
            source: source.into(),
            readonly: !matches!(source, "Local" | "Built-in"),
        })
    }

    /// The host validates the plugins before saving. Check the source again just
    /// before replacing it, as rename would silently unlink a Home Manager symlink.
    pub fn save(&self, original: &Document, text: &str) -> Result<Document, ConfigError> {
        let path = self.path(&original.name)?;
        let error = |message: &str| no_position(path.display().to_string(), message.to_owned());
        let io_error = |e| error(&format!("cannot save profile: {e}"));
        if original.readonly {
            return Err(error("this profile is read-only"));
        }
        self.parse(&original.name, text)?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)
            .map_err(io_error)?;
        let mut file = tempfile::NamedTempFile::new_in(&self.dir).map_err(io_error)?;
        file.write_all(text.as_bytes()).map_err(io_error)?;
        file.as_file().sync_all().map_err(io_error)?;
        // Serialize concurrent saves by mh, even when the profile has no file yet.
        let dir = fs::File::open(&self.dir).map_err(io_error)?;
        dir.lock().map_err(io_error)?;
        let current = self.document(&original.name)?;
        if current.readonly {
            return Err(error("this profile is read-only"));
        }
        if &current != original {
            return Err(error(
                "the profile changed on disk. Reload it before saving",
            ));
        }
        if current.source == "Built-in" {
            file.persist_noclobber(&path)
                .map_err(|e| io_error(e.error))?;
        } else {
            file.persist(&path).map_err(|e| io_error(e.error))?;
        }
        Ok(Document {
            text: text.into(),
            source: "Local".into(),
            ..current
        })
    }
}

fn in_store(path: &Path) -> bool {
    path.canonicalize()
        .is_ok_and(|target| target.starts_with("/nix/store"))
}
