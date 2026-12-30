use std::io::{self, ErrorKind, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use contract_auth::Secret;

/// The file with the token that both sides know.
#[derive(Clone, Debug)]
pub struct TokenFile(PathBuf);

impl TokenFile {
    /// `setting` can begin with `~/`. A relative path starts at the config directory.
    /// `None` is the file `token` there.
    pub fn new(setting: Option<&str>, config: &Path) -> Self {
        let setting = setting.unwrap_or("token");
        let home = setting.strip_prefix("~/").zip(std::env::home_dir());
        Self(match home {
            Some((rest, home)) => home.join(rest),
            None => config.join(setting),
        })
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// The error names the file.
    pub fn read(&self) -> io::Result<Secret> {
        let shown = self.0.display();
        let text = std::fs::read_to_string(&self.0).map_err(|e| {
            io::Error::new(e.kind(), format!("cannot read the token file {shown}: {e}"))
        })?;
        let token = text.trim();
        // It goes into a header.
        if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
            let message = format!("the token in {shown} must be ASCII without spaces");
            return Err(io::Error::new(ErrorKind::InvalidData, message));
        }
        Ok(Secret::new(token))
    }

    /// Makes a new token when there is no file. Returns whether it did.
    pub fn create(&self) -> io::Result<bool> {
        let mut options = std::fs::OpenOptions::new();
        let file = options.write(true).create_new(true).mode(0o600);
        let result = match file.open(&self.0) {
            Ok(mut file) => {
                // Each one has 122 random bits.
                let (a, b) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
                writeln!(file, "{}{}", a.simple(), b.simple()).map(|()| true)
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(e),
        };
        result.map_err(|e| {
            let shown = self.0.display();
            io::Error::new(e.kind(), format!("cannot make the token file {shown}: {e}"))
        })
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn a_token_is_made_once() {
        let dir = tempfile::tempdir().unwrap();
        let file = TokenFile::new(None, dir.path());
        assert!(file.read().is_err());
        assert!(file.create().unwrap());
        let token = file.read().unwrap();
        assert_eq!(token.expose().len(), 64);
        let mode = std::fs::metadata(file.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(!file.create().unwrap());
        assert_eq!(file.read().unwrap(), token);

        std::fs::write(file.path(), "two words").unwrap();
        assert!(file.read().is_err());
    }

    #[test]
    fn where_the_file_is() {
        let path = |setting| TokenFile::new(Some(setting), Path::new("/c")).0;
        assert_eq!(path("t"), Path::new("/c/t"));
        assert_eq!(path("/x/t"), Path::new("/x/t"));
        assert_eq!(path("~/t"), std::env::home_dir().unwrap().join("t"));
    }
}
