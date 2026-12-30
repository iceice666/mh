//! The lock of the data directory: an exclusive `flock` on a file of its own, with the
//! pid of the holder in the file. The lock ends with the process, also after `kill -9`.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read as _, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, bail};

/// The holder writes its pid right after it gets the lock. Whoever loses waits this
/// long, or it reads the pid of an earlier holder.
const PID_DELAY: Duration = Duration::from_millis(20);

/// The lock is held until the returned file is dropped.
pub async fn acquire(path: &Path) -> anyhow::Result<File> {
    let shown = path.display();
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("cannot open the lock file {shown}"))?;
    match file.try_lock() {
        Ok(()) => {
            file.set_len(0)?;
            file.write_all(std::process::id().to_string().as_bytes())?;
            Ok(file)
        }
        Err(TryLockError::WouldBlock) => {
            tokio::time::sleep(PID_DELAY).await;
            let mut pid = String::new();
            file.read_to_string(&mut pid)?;
            let holder = match pid.trim().parse::<u32>() {
                Ok(pid) => format!("the process {pid}"),
                Err(_) => "another process".to_string(),
            };
            bail!("{holder} already uses the session database ({shown} is locked)");
        }
        Err(TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("cannot lock the file {shown}"))
        }
    }
}
