//! The data directory lock: an exclusive `flock` on one file, with the pid of
//! the holder written into the file so that a second process can report it.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Duration;

pub enum Acquire {
    Held(File),
    /// The text found in the lock file. It is the pid of the holder only if
    /// the holder had already written it.
    Busy(String),
}

/// `settle` is how long a process that lost waits before it reads the file.
/// The holder writes its tag right after it takes the lock, so without a wait
/// the loser can read what the previous holder left.
pub fn acquire(path: &Path, tag: &str, settle: Duration) -> std::io::Result<Acquire> {
    acquire_with_gap(path, tag, settle, Duration::ZERO)
}

/// `gap` delays the write of the tag, to make the window after the lock wide
/// enough to hit in a test.
pub fn acquire_with_gap(
    path: &Path,
    tag: &str,
    settle: Duration,
    gap: Duration,
) -> std::io::Result<Acquire> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => {
            if !gap.is_zero() {
                std::thread::sleep(gap);
            }
            file.set_len(0)?;
            file.seek(SeekFrom::Start(0))?;
            file.write_all(tag.as_bytes())?;
            file.sync_data()?;
            Ok(Acquire::Held(file))
        }
        Err(TryLockError::WouldBlock) => {
            if !settle.is_zero() {
                std::thread::sleep(settle);
            }
            let mut text = String::new();
            file.seek(SeekFrom::Start(0))?;
            file.read_to_string(&mut text)?;
            Ok(Acquire::Busy(text))
        }
        Err(TryLockError::Error(e)) => Err(e),
    }
}
