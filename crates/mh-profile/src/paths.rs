use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

/// Look up an API key without exporting the contents of .env to child processes.
/// Read only the config directory, never a project's .env.
pub fn env_key(config_dir: &Path, name: &str) -> Option<String> {
    let nonempty = |value: String| {
        let value = value.trim();
        (!value.is_empty()).then(|| value.to_owned())
    };
    std::env::var(name).ok().and_then(nonempty).or_else(|| {
        let text = std::fs::read_to_string(config_dir.join(".env")).ok()?;
        // Parse errors can include the secret itself. Skip malformed entries.
        dotenvy::from_read_iter(text.as_bytes())
            .flatten()
            .find(|(key, _)| key == name)
            .and_then(|(_, value)| nonempty(value))
    })
}

/// The four directories of mh, by the XDG Base Directory rules. macOS uses the same
/// ones.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    /// Profiles, keys, tokens and JS plugins.
    pub config: PathBuf,
    /// The session database, long tool outputs and credentials.
    pub data: PathBuf,
    /// The log file.
    pub state: PathBuf,
    pub cache: PathBuf,
}

#[derive(Debug, thiserror::Error)]
#[error("cannot find the home directory: HOME is not set to an absolute path")]
pub struct PathsError;

impl Paths {
    pub fn from_env() -> Result<Self, PathsError> {
        Self::resolve(|name| std::env::var_os(name))
    }

    fn resolve(var: impl Fn(&str) -> Option<OsString>) -> Result<Self, PathsError> {
        // The XDG rules say that a relative path in a variable is ignored.
        let absolute = |name: &str| var(name).map(PathBuf::from).filter(|p| p.is_absolute());
        let dir = |name: &str, default: &str| match absolute(name) {
            Some(path) => Ok(path.join("mh")),
            None => Ok(absolute("HOME").ok_or(PathsError)?.join(default).join("mh")),
        };
        Ok(Self {
            config: dir("XDG_CONFIG_HOME", ".config")?,
            data: dir("XDG_DATA_HOME", ".local/share")?,
            state: dir("XDG_STATE_HOME", ".local/state")?,
            cache: dir("XDG_CACHE_HOME", ".cache")?,
        })
    }

    /// All four in one directory, for tests.
    pub fn under(root: &Path) -> Self {
        Self {
            config: root.join("config"),
            data: root.join("data"),
            state: root.join("state"),
            cache: root.join("cache"),
        }
    }

    pub fn all(&self) -> [&Path; 4] {
        [&self.config, &self.data, &self.state, &self.cache]
    }

    /// Makes the directories that are missing. Only the user can open them.
    pub fn create(&self) -> io::Result<()> {
        use std::os::unix::fs::DirBuilderExt as _;
        for dir in self.all() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_wins_over_dotenv() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".env"), "HOME=from-file\n").unwrap();
        assert_eq!(env_key(dir.path(), "HOME"), std::env::var("HOME").ok());
    }

    fn paths(vars: &[(&str, &str)]) -> Result<Paths, PathsError> {
        let find = |name: &str| vars.iter().find(|(n, _)| *n == name);
        Paths::resolve(|name| find(name).map(|(_, value)| value.into()))
    }

    #[test]
    fn variables_win_over_the_defaults() {
        let got = paths(&[("HOME", "/home/u"), ("XDG_DATA_HOME", "/data")]).unwrap();
        assert_eq!(got.config, Path::new("/home/u/.config/mh"));
        assert_eq!(got.data, Path::new("/data/mh"));
        assert_eq!(got.state, Path::new("/home/u/.local/state/mh"));
        assert_eq!(got.cache, Path::new("/home/u/.cache/mh"));
    }

    #[test]
    fn a_relative_variable_is_ignored() {
        let got = paths(&[("HOME", "/home/u"), ("XDG_CACHE_HOME", "cache")]).unwrap();
        assert_eq!(got.cache, Path::new("/home/u/.cache/mh"));
        assert!(paths(&[("HOME", "home")]).is_err());
    }
}
