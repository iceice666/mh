//! The two files of the window: `window.toml` with the settings, and `window.json` with
//! what the window remembers about itself. Both are on the machine of the window.

use std::fs::{DirBuilder, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use contract_ui::Prefs;
use serde_json::{Map, Value};

pub const PREFS: &str = "window.toml";
pub const STATE: &str = "window.json";
pub const INBOX_STATE: &str = "native-window.json";

#[derive(Clone, Debug)]
pub struct Files {
    pub prefs: PathBuf,
    pub state: PathBuf,
}

impl Files {
    pub fn new(config: &Path, state: &Path) -> Self {
        Self {
            prefs: config.join(PREFS),
            state: state.join(STATE),
        }
    }

    /// The settings, and what is wrong with the file. The window opens also then, with
    /// the defaults: the settings page wrote this file, so the user may have no other
    /// way to it.
    pub fn read_prefs(&self) -> (Prefs, Option<String>) {
        let text = match std::fs::read_to_string(&self.prefs) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return (Prefs::default(), None);
            }
            Err(error) => return (Prefs::default(), Some(self.problem(&error))),
        };
        match toml::from_str::<Prefs>(&text) {
            Ok(prefs) => (prefs, None),
            // The message of the parser has the line and the column.
            Err(error) => (Prefs::default(), Some(self.problem(&error))),
        }
    }

    fn problem(&self, error: &dyn std::fmt::Display) -> String {
        let file = self.prefs.display();
        format!("The settings in {file} are not used: {error}")
    }

    pub fn write_prefs(&self, prefs: &Prefs) -> io::Result<()> {
        let text = toml::to_string_pretty(prefs).map_err(io::Error::other)?;
        write(&self.prefs, text.as_bytes())
    }

    /// A file that cannot be read is like no file.
    pub fn read_state(&self) -> Map<String, Value> {
        // On the first launch after the profiles merged, keep the previous desktop's
        // drafts and layout. Once saved, the inbox window has its own state.
        let text = match std::fs::read(&self.state) {
            Err(error)
                if error.kind() == io::ErrorKind::NotFound && self.state.ends_with(INBOX_STATE) =>
            {
                std::fs::read(self.state.with_file_name(STATE)).unwrap_or_default()
            }
            result => result.unwrap_or_default(),
        };
        serde_json::from_slice(&text).unwrap_or_default()
    }

    pub fn write_state(&self, state: &Map<String, Value>) -> io::Result<()> {
        let text = serde_json::to_vec_pretty(state).map_err(io::Error::other)?;
        write(&self.state, &text)
    }
}

/// A reader sees the old file or the new one, never a half. Only the user can read it.
fn write(file: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = file.parent().unwrap_or(Path::new("."));
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let new = dir.join(format!(".{name}.new"));
    let _ = std::fs::remove_file(&new);
    let mut options = OpenOptions::new();
    let mut out = options
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&new)?;
    let written = out
        .write_all(bytes)
        .and_then(|()| out.sync_all())
        .and_then(|()| std::fs::rename(&new, file));
    if written.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    written
}

#[cfg(test)]
mod tests {
    use contract_ui::{ThemeChoice, WhileBusy};
    use serde_json::json;

    use super::*;

    #[test]
    fn the_settings_survive_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let files = Files::new(&dir.path().join("config"), &dir.path().join("state"));
        assert_eq!(files.read_prefs(), (Prefs::default(), None));
        let mut prefs = Prefs::default();
        prefs.general.enter_while_busy = WhileBusy::Steer;
        prefs.appearance.theme = ThemeChoice::Dark;
        prefs.appearance.font_size = Some(15.0);
        prefs.notifications.done = false;
        prefs.models.hidden = vec!["p/m".into()];
        let keys = [("shell.toggle_left", "secondary-u"), ("sessions.new", "")];
        prefs.shortcuts = keys.map(|(k, v)| (k.to_string(), v.to_string())).into();
        files.write_prefs(&prefs).unwrap();
        assert_eq!(files.read_prefs(), (prefs, None));

        // A file by hand can have only a part, and a mistake is named with its place.
        std::fs::write(&files.prefs, "[appearance]\ntheme = \"light\"\n").unwrap();
        let (read, problem) = files.read_prefs();
        assert_eq!((read.appearance.theme, problem), (ThemeChoice::Light, None));
        std::fs::write(&files.prefs, "[general]\nrestore = true\n").unwrap();
        let (read, problem) = files.read_prefs();
        let problem = problem.unwrap();
        assert_eq!(read, Prefs::default());
        assert!(
            problem.contains("line 2") && problem.contains("restore"),
            "{problem}"
        );
    }

    #[test]
    fn the_inbox_inherits_desktop_state_only_until_its_first_save() {
        let dir = tempfile::tempdir().unwrap();
        let desktop = Files::new(dir.path(), dir.path());
        let mut inbox = desktop.clone();
        inbox.state.set_file_name(INBOX_STATE);
        let state = Map::from_iter([("chat.drafts".into(), json!({"new": "draft"}))]);
        desktop.write_state(&state).unwrap();
        assert_eq!(inbox.read_state(), state);
        inbox.write_state(&Map::new()).unwrap();
        assert!(inbox.read_state().is_empty());
        assert_eq!(desktop.read_state(), state);
    }

    #[test]
    fn the_state_survives_the_file() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let files = Files::new(dir.path(), &dir.path().join("state"));
        assert!(files.read_state().is_empty());
        let mut state = Map::new();
        state.insert("shell".into(), json!({"left": {"open": false}}));
        files.write_state(&state).unwrap();
        assert_eq!(files.read_state(), state);
        let mode = std::fs::metadata(&files.state)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(
            std::fs::read_dir(dir.path().join("state")).unwrap().count(),
            1
        );
        std::fs::write(&files.state, "{broken").unwrap();
        assert!(files.read_state().is_empty());
    }
}
