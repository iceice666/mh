//! Local desktop approval and per-browser credentials. The web side supplies the
//! same trusted, canonical origin at claim time and on every subsequent check.

use std::fs::File;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, ensure};
use rustix::fs::{AtFlags, Mode, OFlags, mkdirat, open, openat, renameat, unlinkat};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub const CODE_SECONDS: u64 = 300;
pub const CHALLENGE_SECONDS: u64 = 120;
pub const DEVICE_SECONDS: u64 = 30 * 86400;

#[derive(Clone)]
pub struct Devices {
    data: PathBuf,
}

#[derive(Default, Serialize, Deserialize)]
struct State {
    pairing: Option<Pairing>,
    devices: Vec<Device>,
}

#[derive(Serialize, Deserialize)]
enum Pairing {
    Issued {
        code: Hash,
        until: u64,
    },
    Claimed {
        challenge: Hash,
        token: Hash,
        until: u64,
    },
}

#[derive(Serialize, Deserialize)]
struct Device {
    id: String,
    token: Hash,
    expires: u64,
}

type Hash = [u8; 32];

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn short() -> String {
    // The first 48 bits precede the UUID version and variant bits.
    Uuid::new_v4().simple().to_string()[..12].to_owned()
}

fn digest(value: &str) -> Hash {
    Sha256::digest(value.as_bytes()).into()
}

fn credential(token: &str, origin: &str) -> Hash {
    Sha256::new()
        .chain_update(token)
        .chain_update(origin)
        .finalize()
        .into()
}

impl Devices {
    /// `data` is the existing Paths.data directory.
    pub fn new(data: &Path) -> Result<Self> {
        let store = Self {
            data: data.to_owned(),
        };
        store.directory(true)?;
        Ok(store)
    }

    /// Starting over cancels any outstanding code or unconfirmed claim.
    pub fn pair(&self) -> Result<String> {
        self.update(|state, now| {
            let code = short();
            state.pairing = Some(Pairing::Issued {
                code: digest(&code),
                until: now + CODE_SECONDS,
            });
            Ok(code)
        })
    }

    /// Return the cookie value and the challenge to display on the phone.
    /// The cookie does not authenticate any request until local confirmation.
    pub fn claim(&self, code: &str, origin: &str) -> Result<(String, String)> {
        ensure!(!origin.is_empty(), "missing remote origin");
        self.update(|state, now| {
            ensure!(
                matches!(&state.pairing, Some(Pairing::Issued { code: expected, until })
                if now < *until && digest(code) == *expected),
                "invalid or expired pairing code"
            );
            let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
            let challenge = short();
            state.pairing = Some(Pairing::Claimed {
                challenge: digest(&challenge),
                token: credential(&token, origin),
                until: now + CHALLENGE_SECONDS,
            });
            Ok((token, challenge))
        })
    }

    pub fn confirm(&self, challenge: &str) -> Result<String> {
        self.update(|state, now| {
            let Some(Pairing::Claimed {
                challenge: expected,
                token,
                until,
            }) = state.pairing.take()
            else {
                anyhow::bail!("no device awaiting confirmation");
            };
            ensure!(
                now < until && digest(challenge) == expected,
                "invalid or expired challenge"
            );
            let id = short();
            ensure!(
                !state.devices.iter().any(|d| d.id == id),
                "duplicate device id"
            );
            state.devices.push(Device {
                id: id.clone(),
                token,
                expires: now + DEVICE_SECONDS,
            });
            Ok(id)
        })
    }

    /// Only public ids and remaining lifetimes in seconds, never secrets or hashes.
    pub fn list(&self) -> Result<Vec<(String, u64)>> {
        let state = read(&self.directory(false)?)?;
        let now = now()?;
        Ok(state
            .devices
            .into_iter()
            .filter(|d| d.expires > now)
            .map(|d| (d.id, d.expires - now))
            .collect())
    }

    pub fn revoke(&self, id: &str) -> Result<()> {
        self.update(|state, _| {
            let index = state
                .devices
                .iter()
                .position(|d| d.id == id)
                .context("no such active device")?;
            state.devices.remove(index);
            Ok(())
        })
    }

    /// Reopen the small snapshot on every check, including during SSE. No writer
    /// lock, positive cache or grace period after another process revokes a device.
    pub fn valid(&self, token: &str, origin: &str) -> bool {
        if token.len() != 64 || origin.is_empty() {
            return false;
        }
        let Ok(state) = self.directory(false).and_then(|dir| read(&dir)) else {
            return false;
        };
        let Ok(now) = now() else {
            return false;
        };
        let hash = credential(token, origin);
        state
            .devices
            .iter()
            .any(|d| d.expires > now && d.token == hash)
    }

    fn update<T>(&self, change: impl FnOnce(&mut State, u64) -> Result<T>) -> Result<T> {
        let dir = self.directory(false)?;
        // Lock a stable inode, not the state file that gets replaced. Each
        // caller opens it separately so threads contend just like processes.
        let lock = File::from(openat(
            &dir,
            "lock",
            FLAGS | OFlags::RDWR | OFlags::CREATE,
            Mode::from_raw_mode(0o600),
        )?);
        private_file(&lock)?;
        lock.lock()?;
        let mut state = read(&dir)?;
        let now = now()?;
        state.devices.retain(|d| d.expires > now);
        let result = change(&mut state, now)?;
        save(&dir, &state)?;
        Ok(result)
    }

    fn directory(&self, create: bool) -> Result<File> {
        let flags = FLAGS | OFlags::RDONLY | OFlags::DIRECTORY;
        let data = File::from(open(&self.data, flags, Mode::empty())?);
        let meta = data.metadata()?;
        let uid = rustix::process::geteuid().as_raw();
        ensure!(
            meta.uid() == uid && meta.mode() & 0o022 == 0,
            "unsafe mh data directory"
        );
        if create {
            match mkdirat(&data, "remote-web", Mode::RWXU) {
                Ok(()) | Err(Errno::EXIST) => (),
                Err(e) => return Err(e.into()),
            }
        }
        let dir = File::from(openat(&data, "remote-web", flags, Mode::empty())?);
        let meta = dir.metadata()?;
        ensure!(
            meta.uid() == uid && meta.mode() & 0o077 == 0,
            "unsafe remote-web directory"
        );
        Ok(dir)
    }
}

const FLAGS: OFlags = OFlags::NOFOLLOW
    .union(OFlags::CLOEXEC)
    .union(OFlags::NONBLOCK);
const STATE: &str = "devices.json";
const LIMIT: usize = 256 * 1024;

fn private_file(file: &File) -> Result<()> {
    let meta = file.metadata()?;
    ensure!(
        meta.is_file()
            && meta.nlink() == 1
            && meta.uid() == rustix::process::geteuid().as_raw()
            && meta.mode() & 0o077 == 0,
        "unsafe remote-web file"
    );
    Ok(())
}

fn read(dir: &File) -> Result<State> {
    let file = match openat(dir, STATE, FLAGS | OFlags::RDONLY, Mode::empty()) {
        Ok(fd) => File::from(fd),
        Err(Errno::NOENT) => return Ok(State::default()),
        Err(e) => return Err(e.into()),
    };
    private_file(&file)?;
    // A handful of devices fit in one read even with JSON-encoded digests.
    let mut bytes = Vec::with_capacity(4096);
    file.take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= LIMIT, "remote device state too large");
    serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("invalid remote device state"))
}

fn save(dir: &File, state: &State) -> Result<()> {
    let bytes = serde_json::to_vec(state)?;
    ensure!(bytes.len() <= LIMIT, "remote device state too large");
    let name = format!(".tmp-{}", Uuid::new_v4());
    let mut file = File::from(openat(
        dir,
        name.as_str(),
        FLAGS | OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
        Mode::from_raw_mode(0o600),
    )?);
    let result = (|| -> Result<()> {
        file.write_all(&bytes)?;
        file.sync_all()?;
        renameat(dir, name.as_str(), dir, STATE)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = unlinkat(dir, name.as_str(), AtFlags::empty());
    }
    result?;
    dir.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    const ORIGIN: &str = "https://desktop.example";

    #[test]
    fn desktop_approval_and_revocation_are_visible_to_the_server() -> Result<()> {
        let data = tempfile::tempdir()?;
        let cli = Devices::new(data.path())?;
        let server = Devices::new(data.path())?;
        let path = data.path().join("remote-web").join(STATE);
        let code = cli.pair()?;
        assert!(!fs::read_to_string(&path)?.contains(&code));
        assert!(server.claim("wrong", ORIGIN).is_err());
        let (token, challenge) = server.claim(&code, ORIGIN)?;
        assert!(server.claim(&code, ORIGIN).is_err());
        let saved = fs::read_to_string(&path)?;
        assert!(!saved.contains(&token) && !saved.contains(&challenge));
        assert!(cli.list()?.is_empty());
        assert!(cli.confirm("wrong").is_err());
        assert!(!server.valid(&token, ORIGIN));
        let id = cli.confirm(&challenge)?;
        assert!(cli.confirm(&challenge).is_err());
        assert_eq!(cli.list()?[0].0, id);
        assert!(!fs::read_to_string(&path)?.contains(&token));
        assert!(!server.valid(&token, "https://other.example"));
        assert!(server.valid(&token, ORIGIN));
        let (second, challenge) = server.claim(&cli.pair()?, ORIGIN)?;
        cli.confirm(&challenge)?;
        cli.revoke(&id)?;
        assert!(!server.valid(&token, ORIGIN));
        assert!(server.valid(&second, ORIGIN));
        Ok(())
    }

    #[test]
    fn only_one_concurrent_claim_wins() -> Result<()> {
        let data = tempfile::tempdir()?;
        let store = Devices::new(data.path())?;
        let code = store.pair()?;
        std::thread::scope(|scope| {
            let claim = || store.claim(&code, ORIGIN).is_ok();
            let other = scope.spawn(claim);
            assert_ne!(claim(), other.join().unwrap());
        });
        Ok(())
    }

    #[test]
    fn deadlines_and_replacement() -> Result<()> {
        let data = tempfile::tempdir()?;
        let store = Devices::new(data.path())?;
        let expire = || {
            store.update(|state, now| {
                match state.pairing.as_mut() {
                    Some(Pairing::Issued { until, .. } | Pairing::Claimed { until, .. }) => {
                        *until = now
                    }
                    None => state.devices[0].expires = now,
                }
                Ok(())
            })
        };
        let code = store.pair()?;
        expire()?;
        assert!(store.claim(&code, ORIGIN).is_err());
        let claim = || store.claim(&store.pair()?, ORIGIN);
        let (_, challenge) = claim()?;
        expire()?;
        assert!(store.confirm(&challenge).is_err());
        let (_, old) = claim()?;
        let (token, challenge) = claim()?;
        assert!(store.confirm(&old).is_err());
        store.confirm(&challenge)?;
        expire()?;
        assert!(!store.valid(&token, ORIGIN));
        assert!(store.list()?.is_empty());
        Ok(())
    }

    #[test]
    fn unsafe_paths_and_corrupt_state_fail_closed() -> Result<()> {
        let data = tempfile::tempdir()?;
        let dir = data.path().join("remote-web");
        symlink(data.path(), &dir)?;
        assert!(Devices::new(data.path()).is_err());
        fs::remove_file(&dir)?;
        let store = Devices::new(data.path())?;
        let (token, challenge) = store.claim(&store.pair()?, ORIGIN)?;
        store.confirm(&challenge)?;
        let path = dir.join(STATE);
        assert_eq!(dir.metadata()?.mode() & 0o777, 0o700);
        assert_eq!(path.metadata()?.mode() & 0o777, 0o600);
        let other = dir.join("other");
        fs::rename(&path, &other)?;
        symlink(&other, &path)?;
        assert!(!store.valid(&token, ORIGIN));
        assert!(store.pair().is_err());
        fs::rename(&other, &path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        assert!(!store.valid(&token, ORIGIN));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        fs::write(&path, "not json")?;
        assert!(!store.valid(&token, ORIGIN));
        assert!(store.pair().is_err());
        Ok(())
    }
}
