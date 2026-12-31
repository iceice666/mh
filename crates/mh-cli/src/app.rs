//! What is different when macOS opens mh as an app, from the Finder or the Dock. There is
//! no terminal then: nobody reads stderr, the working directory is `/`, and the
//! environment has nothing of what the shell of the user sets, like the rest of `PATH`.

use std::ffi::{OsStr, OsString};
use std::io::{IsTerminal as _, Read as _};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use rustix::process::{Pid, Signal, kill_process_group};

/// How long the start waits for the shell of the user. Some need long for their files.
const SHELL: Duration = Duration::from_secs(10);

/// Around the variables, because the files of the shell can print something too.
const MARK: &str = "--mh-environment--";

/// These belong to the shell that was asked.
const OF_THE_SHELL: [&str; 5] = ["_", "OLDPWD", "PWD", "SHLVL", "TERM"];

type Variables = Vec<(OsString, OsString)>;

/// Whether the system opened mh, and not a terminal.
pub fn is_opened() -> bool {
    let is_at_root = std::env::current_dir().is_ok_and(|cwd| cwd == Path::new("/"));
    is_at_root && !std::io::stderr().is_terminal() && ui_native_api::app_bundle().is_some()
}

/// Starts this program again in the same process, with the environment of a login shell
/// and with `--no-directory`. Returns only when that is not possible, with the reason.
pub fn start_again() -> anyhow::Error {
    let shell = std::env::var_os("SHELL").map(PathBuf::from);
    let shell = shell.unwrap_or_else(|| PathBuf::from("/bin/zsh"));
    let again = || -> anyhow::Result<std::io::Error> {
        let variables = login_variables(&shell, SHELL)?;
        let mut program = Command::new(std::env::current_exe()?);
        program.args(std::env::args_os().skip(1));
        program.arg("--no-directory").envs(variables);
        Ok(program.exec())
    };
    let error = again().unwrap_or_else(|error| std::io::Error::other(format!("{error:#}")));
    anyhow::Error::from(error).context(format!("no environment from {}", shell.display()))
}

/// The environment that the user has in a terminal.
fn login_variables(shell: &Path, patience: Duration) -> anyhow::Result<Variables> {
    let script = format!("printf %s {MARK}; /usr/bin/env -0; printf %s {MARK}");
    // Many people set `PATH` in a file that only an interactive shell reads.
    let mut child = Command::new(shell)
        .args(["-l", "-i", "-c", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    let output = child.stdout.take();
    let (send, variables) = mpsc::channel();
    // Something that the shell left in the background can keep the pipe open, so this
    // stops at the second mark and not at the end.
    std::thread::spawn(move || {
        let (mut output, mut text, mut chunk) = (output?, Vec::new(), [0; 4096]);
        loop {
            let n = output.read(&mut chunk).ok().filter(|n| *n > 0)?;
            text.extend_from_slice(&chunk[..n]);
            if let Some(variables) = parse(&text) {
                return send.send(variables).ok();
            }
        }
    });
    let got = variables.recv_timeout(patience);
    if got.is_err()
        && let Some(group) = i32::try_from(child.id()).ok().and_then(Pid::from_raw)
    {
        let _ = kill_process_group(group, Signal::KILL);
    }
    let _ = child.wait();
    got.map_err(|_| anyhow::anyhow!("the shell did not say its variables"))
}

/// `None` until both marks are there.
fn parse(text: &[u8]) -> Option<Variables> {
    let mark = MARK.as_bytes();
    let find = |text: &[u8]| text.windows(mark.len()).position(|part| part == mark);
    let text = &text[find(text)? + mark.len()..];
    let text = &text[..find(text)?];
    let variables = text.split(|byte| *byte == 0).filter_map(|line| {
        let at = line.iter().position(|byte| *byte == b'=')?;
        let (name, value) = (OsStr::from_bytes(&line[..at]), &line[at + 1..]);
        let is_ours = !name.is_empty() && !OF_THE_SHELL.iter().any(|own| name == *own);
        is_ours.then(|| (name.to_owned(), OsStr::from_bytes(value).to_owned()))
    });
    Some(variables.collect())
}

/// Shows why mh ends, and waits until the user has read it.
pub fn say(error: &anyhow::Error) {
    let script = [
        "on run argv",
        "activate",
        "display alert \"mh cannot go on\" message (item 1 of argv) as critical",
        "end run",
    ];
    let mut dialog = Command::new("/usr/bin/osascript");
    for line in script {
        dialog.args(["-e", line]);
    }
    let _ = dialog.arg(format!("{error:#}")).output();
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;
    use std::time::Instant;

    use super::*;

    fn shell(dir: &Path, script: &str) -> PathBuf {
        let path = dir.join("shell");
        fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn the_variables_come_from_the_files_of_the_shell() {
        let dir = tempfile::tempdir().unwrap();
        // It prints something first, and leaves a program with the pipe behind.
        let script =
            "echo Welcome; sleep 30 &\nexport MH_TEST='two\nlines = 2'\nexec /bin/sh -c \"$4\"";
        let start = Instant::now();
        let got = login_variables(&shell(dir.path(), script), SHELL).unwrap();
        assert!(start.elapsed() < SHELL);
        let value = |name: &str| got.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone());
        assert_eq!(value("MH_TEST"), Some("two\nlines = 2".into()));
        assert!(value("PATH").is_some());
        assert_eq!(value("PWD"), None);
    }

    #[test]
    fn a_broken_shell_does_not_stop_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let short = Duration::from_millis(300);
        let start = Instant::now();
        assert!(login_variables(&shell(dir.path(), "exit 1"), SHELL).is_err());
        assert!(login_variables(&shell(dir.path(), "sleep 30"), short).is_err());
        assert!(login_variables(&dir.path().join("nothing"), SHELL).is_err());
        assert!(start.elapsed() < SHELL);
    }
}
