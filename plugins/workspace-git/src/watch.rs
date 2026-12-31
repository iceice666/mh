//! Tells when something in a working directory changed.

use std::path::{Path, PathBuf};
use std::time::Duration;

use contract_workspace::ChangeStream;
use futures_util::StreamExt as _;
use futures_util::stream;
use notify::{RecursiveMode, Watcher as _};
use tokio::sync::mpsc;

/// The wait after a change, so that many files at once are one signal.
const QUIET: Duration = Duration::from_millis(300);
/// With changes all the time, like during a build, a signal comes this often.
const AT_LEAST: Duration = Duration::from_secs(2);

/// Whether a change of this path can change what a panel shows. Inside of the git
/// directory only a few files do, and git writes many others there.
fn counts(cwd: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(cwd) else {
        return true;
    };
    let mut parts = relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy());
    let Some(at) = parts.position(|part| part == ".git") else {
        return true;
    };
    let inside: Vec<_> = relative.components().skip(at + 1).collect();
    let first = inside
        .first()
        .map(|part| part.as_os_str().to_string_lossy());
    matches!(first.as_deref(), Some("HEAD" | "index" | "refs"))
}

struct Watching {
    changed: mpsc::UnboundedReceiver<()>,
    /// Stops when it is dropped.
    _watcher: Option<notify::RecommendedWatcher>,
}

/// A signal after each change below `cwd`. When the directory cannot be watched, there
/// is never a signal: the panels still work, and are only not up to date by themselves.
pub fn changes(cwd: PathBuf) -> ChangeStream {
    let (send, changed) = mpsc::unbounded_channel();
    let root = cwd.clone();
    let on_event = move |event: notify::Result<notify::Event>| {
        let Ok(event) = event else {
            return;
        };
        // Our own reading is an event on Linux.
        if !event.kind.is_access() && event.paths.iter().any(|path| counts(&root, path)) {
            let _ = send.send(());
        }
    };
    let watcher = notify::recommended_watcher(on_event).and_then(|mut watcher| {
        watcher.watch(&cwd, RecursiveMode::Recursive)?;
        Ok(watcher)
    });
    let watcher = match watcher {
        Ok(watcher) => Some(watcher),
        Err(error) => {
            tracing::warn!(dir = %cwd.display(), %error, "cannot watch the working directory");
            None
        }
    };
    let watching = Watching {
        changed,
        _watcher: watcher,
    };
    stream::unfold(watching, |mut watching| async move {
        if watching._watcher.is_none() {
            return std::future::pending().await;
        }
        watching.changed.recv().await?;
        // More changes follow the first one.
        let limit = tokio::time::sleep(AT_LEAST);
        tokio::pin!(limit);
        loop {
            tokio::select! {
                more = tokio::time::timeout(QUIET, watching.changed.recv()) => match more {
                    Ok(Some(())) => {}
                    Ok(None) => return None,
                    Err(_) => break,
                },
                () = &mut limit => break,
            }
        }
        Some(((), watching))
    })
    .boxed()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn most_of_the_git_directory_changes_nothing() {
        let cwd = Path::new("/work");
        for (path, expected) in [
            ("/work/src/a.rs", true),
            ("/work/.gitignore", true),
            ("/work/.git/index", true),
            ("/work/.git/HEAD", true),
            ("/work/.git/refs/heads/main", true),
            ("/work/.git/objects/ab/cdef", false),
            ("/work/.git/index.lock", false),
            ("/work/.git/logs/HEAD", false),
            ("/work/sub/.git/objects/x", false),
        ] {
            assert_eq!(counts(cwd, Path::new(path)), expected, "{path}");
        }
    }
}
