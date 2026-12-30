//! Three ways to keep a file tool inside the working directory.

use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use cap_std::ambient_authority;
use cap_std::fs::Dir;
use rustix::fs::{Mode, OFlags};

pub struct Policy {
    /// The working directory, with symlinks resolved.
    pub cwd: PathBuf,
    /// mh's own directories, with symlinks resolved.
    pub denied: Vec<PathBuf>,
}

fn deny(why: &str) -> io::Error {
    io::Error::new(ErrorKind::PermissionDenied, why.to_string())
}

impl Policy {
    fn check(&self, real: &Path) -> io::Result<()> {
        if !real.starts_with(&self.cwd) {
            return Err(deny("outside the working directory"));
        }
        self.check_denied(real)
    }

    fn check_denied(&self, real: &Path) -> io::Result<()> {
        if self.denied.iter().any(|d| real.starts_with(d)) {
            return Err(deny("inside a directory of mh"));
        }
        Ok(())
    }
}

/// The real path of `full`. When the end of the path does not exist yet, the
/// real path of the part that exists plus the missing names. Refuses a
/// symlink that points at nothing, because a create would follow it.
fn resolve_for_create(full: &Path) -> io::Result<PathBuf> {
    let mut missing = Vec::new();
    let mut current = full.to_path_buf();
    loop {
        match fs::canonicalize(&current) {
            Ok(mut real) => {
                for name in missing.iter().rev() {
                    real.push(name);
                }
                return Ok(real);
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if fs::symlink_metadata(&current).is_ok() {
                    return Err(deny("a symlink that points at nothing"));
                }
                // `..` after a name that does not exist has no file name.
                let name = current
                    .file_name()
                    .ok_or_else(|| deny("`..` after a missing name"))?
                    .to_owned();
                missing.push(name);
                if !current.pop() {
                    return Err(e);
                }
            }
            Err(e) => return Err(e),
        }
    }
}

pub trait Confine {
    fn name(&self) -> &'static str;
    fn read(&self, path: &str) -> io::Result<String>;
    fn write(&self, path: &str, data: &str) -> io::Result<()>;
}

/// A: resolve, compare, then open the path as it was given.
pub struct Naive(pub Policy);

impl Confine for Naive {
    fn name(&self) -> &'static str {
        "resolve, then open the given path"
    }

    fn read(&self, path: &str) -> io::Result<String> {
        let full = self.0.cwd.join(path);
        self.0.check(&fs::canonicalize(&full)?)?;
        fs::read_to_string(&full)
    }

    fn write(&self, path: &str, data: &str) -> io::Result<()> {
        let full = self.0.cwd.join(path);
        let real = match fs::canonicalize(&full) {
            Ok(real) => real,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let parent = full.parent().ok_or_else(|| deny("no parent"))?;
                fs::canonicalize(parent)?
                    .join(full.file_name().ok_or_else(|| deny("no file name"))?)
            }
            Err(e) => return Err(e),
        };
        self.0.check(&real)?;
        fs::write(&full, data)
    }
}

/// B: resolve, compare, then open the resolved path without following a
/// symlink in its last component. Only regular files.
pub struct Careful(pub Policy);

fn nofollow() -> i32 {
    rustix::fs::OFlags::NOFOLLOW.bits() as i32
}

impl Confine for Careful {
    fn name(&self) -> &'static str {
        "resolve, then open the resolved path"
    }

    fn read(&self, path: &str) -> io::Result<String> {
        let real = fs::canonicalize(self.0.cwd.join(path))?;
        self.0.check(&real)?;
        if !fs::metadata(&real)?.is_file() {
            return Err(deny("not a regular file"));
        }
        let mut text = String::new();
        OpenOptions::new()
            .read(true)
            .custom_flags(nofollow())
            .open(&real)?
            .read_to_string(&mut text)?;
        Ok(text)
    }

    fn write(&self, path: &str, data: &str) -> io::Result<()> {
        let real = resolve_for_create(&self.0.cwd.join(path))?;
        self.0.check(&real)?;
        if let Ok(meta) = fs::metadata(&real) {
            if !meta.is_file() {
                return Err(deny("not a regular file"));
            }
        }
        if let Some(parent) = real.parent() {
            fs::create_dir_all(parent)?;
        }
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(nofollow())
            .open(&real)?
            .write_all(data.as_bytes())
    }
}

/// C and D: the kernel keeps the path under a directory handle.
///
/// C hands the path as given to the kernel. The resolved path is used only
/// for mh's own directories. D resolves and checks like B, then hands the
/// resolved path to the kernel, so a path that changes after the check still
/// cannot lead outside.
pub struct Beneath {
    pub policy: Policy,
    pub dir: Dir,
    pub resolve_first: bool,
}

impl Beneath {
    pub fn new(policy: Policy, resolve_first: bool) -> io::Result<Beneath> {
        let dir = Dir::open_ambient_dir(&policy.cwd, ambient_authority())?;
        Ok(Beneath {
            policy,
            dir,
            resolve_first,
        })
    }

    fn relative(&self, path: &str, for_create: bool) -> io::Result<PathBuf> {
        let path = Path::new(path);
        if self.resolve_first {
            let full = self.policy.cwd.join(path);
            let real = if for_create {
                resolve_for_create(&full)?
            } else {
                fs::canonicalize(&full)?
            };
            self.policy.check(&real)?;
            return Ok(real
                .strip_prefix(&self.policy.cwd)
                .expect("checked")
                .to_path_buf());
        }
        let rel = if path.is_absolute() {
            path.strip_prefix(&self.policy.cwd)
                .map_err(|_| deny("an absolute path outside the working directory"))?
                .to_path_buf()
        } else {
            path.to_path_buf()
        };
        let full = self.policy.cwd.join(&rel);
        if let Ok(real) = if for_create {
            resolve_for_create(&full)
        } else {
            fs::canonicalize(&full)
        } {
            self.policy.check_denied(&real)?;
        }
        Ok(rel)
    }
}

impl Confine for Beneath {
    fn name(&self) -> &'static str {
        if self.resolve_first {
            "resolve, then open with cap-std"
        } else {
            "cap-std alone"
        }
    }

    fn read(&self, path: &str) -> io::Result<String> {
        let rel = self.relative(path, false)?;
        if !self.dir.metadata(&rel)?.is_file() {
            return Err(deny("not a regular file"));
        }
        self.dir.read_to_string(&rel)
    }

    fn write(&self, path: &str, data: &str) -> io::Result<()> {
        let rel = self.relative(path, true)?;
        if let Ok(meta) = self.dir.metadata(&rel) {
            if !meta.is_file() {
                return Err(deny("not a regular file"));
            }
        }
        if let Some(parent) = rel.parent().filter(|p| !p.as_os_str().is_empty()) {
            self.dir.create_dir_all(parent)?;
        }
        self.dir.write(&rel, data)
    }
}

/// E: resolve and check like B, then open with `openat2` and refuse every
/// symlink on the way. The resolved path has no symlink in it, so one that
/// shows up was put there after the check. macOS has no `openat2`, but
/// `openat` takes `O_NOFOLLOW_ANY` for the same purpose.
pub struct NoSymlinks {
    pub policy: Policy,
    pub dir: OwnedFd,
}

impl NoSymlinks {
    pub fn new(policy: Policy) -> io::Result<NoSymlinks> {
        let dir = rustix::fs::open(
            &policy.cwd,
            OFlags::DIRECTORY | OFlags::RDONLY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        Ok(NoSymlinks { policy, dir })
    }

    #[cfg(target_os = "macos")]
    fn open(dir: &OwnedFd, name: &Path, flags: OFlags) -> io::Result<OwnedFd> {
        // From <sys/fcntl.h>. rustix has no name for it.
        const NOFOLLOW_ANY: OFlags = OFlags::from_bits_retain(0x2000_0000);
        // `openat` ignores `dir` when the name is absolute, and `..` leaves it.
        let plain = |c: std::path::Component| matches!(c, std::path::Component::Normal(_));
        if !name.components().all(plain) {
            return Err(deny("not a plain relative path"));
        }
        let mode = Mode::from_raw_mode(0o644);
        Ok(rustix::fs::openat(
            dir,
            name,
            flags | OFlags::CLOEXEC | NOFOLLOW_ANY,
            mode,
        )?)
    }

    #[cfg(not(target_os = "macos"))]
    fn open(dir: &OwnedFd, name: &Path, flags: OFlags) -> io::Result<OwnedFd> {
        use rustix::fs::ResolveFlags;
        let resolve =
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS;
        // `openat2` refuses a mode when the call does not create a file.
        let mode = if flags.contains(OFlags::CREATE) {
            Mode::from_raw_mode(0o644)
        } else {
            Mode::empty()
        };
        Ok(rustix::fs::openat2(
            dir,
            name,
            flags | OFlags::CLOEXEC,
            mode,
            resolve,
        )?)
    }
}

impl NoSymlinks {
    /// Opens a name under the working directory with no check before it, as if
    /// the directory had been swapped right after the check.
    pub fn open_unchecked(&self, name: &str) -> io::Result<()> {
        Self::open(&self.dir, Path::new(name), OFlags::RDONLY).map(drop)
    }
}

impl Confine for NoSymlinks {
    fn name(&self) -> &'static str {
        if cfg!(target_os = "macos") {
            "resolve, then openat with O_NOFOLLOW_ANY"
        } else {
            "resolve, then openat2 without symlinks"
        }
    }

    fn read(&self, path: &str) -> io::Result<String> {
        let real = fs::canonicalize(self.policy.cwd.join(path))?;
        self.policy.check(&real)?;
        let rel = real.strip_prefix(&self.policy.cwd).expect("checked");
        // `NONBLOCK` so that a FIFO does not wait for a writer. The file type
        // is read from the open file, not from the path.
        let mut file = fs::File::from(Self::open(
            &self.dir,
            rel,
            OFlags::RDONLY | OFlags::NONBLOCK,
        )?);
        if !file.metadata()?.is_file() {
            return Err(deny("not a regular file"));
        }
        let mut text = String::new();
        file.read_to_string(&mut text)?;
        Ok(text)
    }

    fn write(&self, path: &str, data: &str) -> io::Result<()> {
        let real = resolve_for_create(&self.policy.cwd.join(path))?;
        self.policy.check(&real)?;
        let rel = real.strip_prefix(&self.policy.cwd).expect("checked");
        let name = rel.file_name().ok_or_else(|| deny("no file name"))?;
        // Walk to the parent one directory at a time and make the missing ones.
        let mut dir = self.dir.try_clone()?;
        for part in rel.parent().into_iter().flat_map(Path::components) {
            let part = Path::new(part.as_os_str());
            let flags = OFlags::DIRECTORY | OFlags::RDONLY;
            dir = match Self::open(&dir, part, flags) {
                Ok(next) => next,
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    match rustix::fs::mkdirat(&dir, part, Mode::from_raw_mode(0o755)) {
                        Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                        Err(e) => return Err(e.into()),
                    }
                    Self::open(&dir, part, flags)?
                }
                Err(e) => return Err(e),
            };
        }
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::NONBLOCK;
        let mut file = fs::File::from(Self::open(&dir, Path::new(name), flags)?);
        if !file.metadata()?.is_file() {
            return Err(deny("not a regular file"));
        }
        file.set_len(0)?;
        file.write_all(data.as_bytes())
    }
}
