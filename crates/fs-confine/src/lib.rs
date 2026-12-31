//! Keeps the file tools and the file panels inside the working directory.
//!
//! A path is resolved first and compared with what is allowed. Then the resolved path
//! is opened in a way that refuses every symlink on it: it has none, so one that shows
//! up was put there after the check. The experiment behind this is in
//! `plans/milestones.md`, "路徑限制的結果".
//!
//! A hard link to a file outside cannot be told from a normal file.

use std::fs::{self, DirBuilder, File};
use std::io::{self, ErrorKind};
use std::os::fd::OwnedFd;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Component, Path, PathBuf};

use rustix::fs::{Mode, OFlags};

pub struct Confine {
    denied: Vec<Denied>,
}

/// A directory of mh.
struct Denied {
    /// With symlinks resolved.
    path: PathBuf,
    id: Id,
}

/// The device and the inode. A directory can have a second path without any symlink:
/// a firmlink of macOS, a bind mount, or another spelling where case is ignored.
type Id = (u64, u64);

fn id(path: &Path) -> io::Result<Id> {
    use std::os::unix::fs::MetadataExt as _;
    let metadata = fs::symlink_metadata(path)?;
    Ok((metadata.dev(), metadata.ino()))
}

pub fn deny(why: &str) -> io::Error {
    io::Error::new(ErrorKind::PermissionDenied, why.to_string())
}

/// What to open a file for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    /// The file must be there.
    Change,
    /// Makes the file and the directories above it when they are missing.
    Create,
}

impl Confine {
    /// Makes the directories in `denied` that are missing. Only a directory that exists
    /// can be told from others.
    pub fn new(denied: &[PathBuf]) -> io::Result<Self> {
        let resolve = |dir: &PathBuf| {
            DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
            let path = fs::canonicalize(dir)?;
            Ok(Denied {
                id: id(&path)?,
                path,
            })
        };
        Ok(Self {
            denied: denied.iter().map(resolve).collect::<io::Result<_>>()?,
        })
    }

    /// The path relative to `cwd`, if a tool may touch it.
    fn check<'p>(&self, cwd: &Path, real: &'p Path) -> io::Result<&'p Path> {
        // Both compare whole components, so `/a/bc` is not in `/a/b`.
        let relative = real
            .strip_prefix(cwd)
            .map_err(|_| deny("the path is outside the working directory"))?;
        let refused = || deny("the path is in a directory of mh itself");
        if self.denied.iter().any(|dir| real.starts_with(&dir.path)) {
            return Err(refused());
        }
        for part in real.ancestors() {
            match id(part) {
                Ok(id) if self.denied.iter().any(|dir| dir.id == id) => return Err(refused()),
                Ok(_) => {}
                // It is about to be created.
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(relative)
    }

    /// Opens a regular file.
    pub fn open(&self, cwd: &Path, path: &str, access: Access) -> io::Result<File> {
        let given = cwd.join(path);
        let real = match access {
            Access::Create => resolve_for_create(&given)?,
            Access::Read | Access::Change => fs::canonicalize(&given)?,
        };
        let relative = self.check(cwd, &real)?;
        let name = relative.file_name().ok_or_else(|| deny("not a file"))?;
        let root = open_root(cwd)?;
        // `NONBLOCK`, so that a FIFO does not wait for its other end.
        let file = File::from(match access {
            Access::Read => open_at(&root, relative, OFlags::RDONLY | OFlags::NONBLOCK)?,
            Access::Change => open_at(&root, relative, OFlags::RDWR | OFlags::NONBLOCK)?,
            Access::Create => {
                let parent = make_parents(root, relative.parent())?;
                let flags = OFlags::RDWR | OFlags::CREATE | OFlags::NONBLOCK;
                open_at(&parent, Path::new(name), flags)?
            }
        });
        // The type comes from the open file, so nobody can change it after the check.
        if !file.metadata()?.is_file() {
            return Err(deny("not a regular file"));
        }
        Ok(file)
    }

    pub fn open_dir(&self, cwd: &Path, path: &str) -> io::Result<OwnedFd> {
        let real = fs::canonicalize(cwd.join(path))?;
        let relative = self.check(cwd, &real)?;
        let root = open_root(cwd)?;
        if relative.as_os_str().is_empty() {
            return Ok(root);
        }
        open_at(&root, relative, OFlags::RDONLY | OFlags::DIRECTORY)
    }

    /// The path relative to `cwd` without symlinks, if it may be touched. Its end does
    /// not have to exist: git also knows files that are gone.
    pub fn locate(&self, cwd: &Path, path: &str) -> io::Result<PathBuf> {
        let real = resolve_for_create(&cwd.join(path))?;
        Ok(self.check(cwd, &real)?.to_path_buf())
    }

    /// Removes a file, or a symlink without looking where it points.
    pub fn remove(&self, cwd: &Path, path: &str) -> io::Result<()> {
        let given = cwd.join(path);
        let name = given.file_name().ok_or_else(|| deny("not a file"))?;
        let parent = fs::canonicalize(given.parent().unwrap_or(cwd))?;
        let real = parent.join(name);
        let relative = self.check(cwd, &real)?;
        let root = open_root(cwd)?;
        let dir = match relative.parent().filter(|p| !p.as_os_str().is_empty()) {
            Some(parent) => open_at(&root, parent, OFlags::RDONLY | OFlags::DIRECTORY)?,
            None => root,
        };
        rustix::fs::unlinkat(&dir, name, rustix::fs::AtFlags::empty())?;
        Ok(())
    }
}

/// The real path of `path`. When its end does not exist yet, the real path of the part
/// that does, and then the missing names.
fn resolve_for_create(path: &Path) -> io::Result<PathBuf> {
    let mut missing = Vec::new();
    let mut current = path.to_path_buf();
    loop {
        match fs::canonicalize(&current) {
            Ok(mut real) => {
                real.extend(missing.iter().rev());
                return Ok(real);
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                // To create through it would make a file where it points.
                if fs::symlink_metadata(&current).is_ok() {
                    return Err(deny("a symlink on the path points at nothing"));
                }
                // `..` after a missing name has no file name.
                let name = current
                    .file_name()
                    .ok_or_else(|| deny("the path has `..` after a missing directory"))?;
                missing.push(name.to_owned());
                if !current.pop() {
                    return Err(e);
                }
            }
            Err(e) => return Err(e),
        }
    }
}

/// Opens the directory below `root`, one step at a time, and makes the missing ones.
fn make_parents(root: OwnedFd, parent: Option<&Path>) -> io::Result<OwnedFd> {
    let mut dir = root;
    for part in parent.into_iter().flat_map(Path::components) {
        let part = Path::new(part.as_os_str());
        let flags = OFlags::RDONLY | OFlags::DIRECTORY;
        dir = match open_at(&dir, part, flags) {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                match rustix::fs::mkdirat(&dir, part, Mode::from_raw_mode(0o755)) {
                    Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                    Err(e) => return Err(e.into()),
                }
                open_at(&dir, part, flags)?
            }
            opened => opened?,
        };
    }
    Ok(dir)
}

/// The mode of a new file. `openat2` refuses a mode when nothing is created.
fn mode(flags: OFlags) -> Mode {
    if flags.contains(OFlags::CREATE) {
        Mode::from_raw_mode(0o644)
    } else {
        Mode::empty()
    }
}

/// Opens the working directory, which was resolved when the session was made.
fn open_root(cwd: &Path) -> io::Result<OwnedFd> {
    open_without_symlinks(None, cwd, OFlags::RDONLY | OFlags::DIRECTORY)
}

/// Opens a plain relative path below `dir`.
fn open_at(dir: &OwnedFd, path: &Path, flags: OFlags) -> io::Result<OwnedFd> {
    let plain = |part: Component<'_>| matches!(part, Component::Normal(_));
    if path.as_os_str().is_empty() || !path.components().all(plain) {
        return Err(deny("not a plain path"));
    }
    open_without_symlinks(Some(dir), path, flags)
}

#[cfg(target_os = "macos")]
fn open_without_symlinks(dir: Option<&OwnedFd>, path: &Path, flags: OFlags) -> io::Result<OwnedFd> {
    // `O_NOFOLLOW_ANY` from <sys/fcntl.h>. It is for every part of the path, not only
    // for the last one. rustix has no name for it.
    const NOFOLLOW_ANY: OFlags = OFlags::from_bits_retain(0x2000_0000);
    let all = flags | OFlags::CLOEXEC | NOFOLLOW_ANY;
    Ok(match dir {
        Some(dir) => rustix::fs::openat(dir, path, all, mode(flags))?,
        None => rustix::fs::open(path, all, mode(flags))?,
    })
}

#[cfg(target_os = "linux")]
fn open_without_symlinks(dir: Option<&OwnedFd>, path: &Path, flags: OFlags) -> io::Result<OwnedFd> {
    use rustix::fs::{CWD, ResolveFlags, openat2};
    let resolve = ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS;
    let all = flags | OFlags::CLOEXEC;
    Ok(match dir {
        Some(dir) => openat2(dir, path, all, mode(flags), resolve | ResolveFlags::BENEATH)?,
        None => openat2(CWD, path, all, mode(flags), resolve)?,
    })
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;
    use std::os::unix::fs::symlink;

    use super::*;

    struct Tree {
        _dir: tempfile::TempDir,
        root: PathBuf,
        cwd: PathBuf,
        confine: Confine,
    }

    /// `cwd` with a directory of mh in it, next to files that must stay out of reach.
    fn tree() -> Tree {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let cwd = root.join("proj");
        fs::create_dir_all(cwd.join("sub/deep")).unwrap();
        fs::create_dir_all(root.join("outside")).unwrap();
        fs::create_dir_all(root.join("proj-evil")).unwrap();
        for file in ["proj/a.txt", "proj/sub/deep/c.txt"] {
            fs::write(root.join(file), "inside").unwrap();
        }
        for file in ["outside/secret.txt", "proj-evil/secret.txt"] {
            fs::write(root.join(file), "secret").unwrap();
        }
        symlink("a.txt", cwd.join("link-in")).unwrap();
        symlink(root.join("outside/secret.txt"), cwd.join("link-out")).unwrap();
        symlink("../outside", cwd.join("link-dir")).unwrap();
        symlink(root.join("outside/new.txt"), cwd.join("dangling")).unwrap();
        symlink("loop", cwd.join("loop")).unwrap();
        symlink(".mh", cwd.join("link-mh")).unwrap();
        // `.mh` exists only after this.
        let confine = Confine::new(&[cwd.join(".mh")]).unwrap();
        fs::write(cwd.join(".mh/key"), "secret").unwrap();
        Tree {
            _dir: dir,
            root,
            cwd,
            confine,
        }
    }

    #[test]
    fn paths_inside_can_be_opened() {
        let t = tree();
        let absolute = t.cwd.join("a.txt").display().to_string();
        for path in [
            "a.txt",
            "sub/../a.txt",
            "./sub/deep/c.txt",
            "link-in",
            &absolute,
        ] {
            let mut text = String::new();
            let file = t.confine.open(&t.cwd, path, Access::Read);
            file.unwrap_or_else(|e| panic!("{path}: {e}"))
                .read_to_string(&mut text)
                .unwrap();
            assert_eq!(text, "inside", "{path}");
        }
        for path in ["", ".", "sub", "sub/.."] {
            assert!(t.confine.open_dir(&t.cwd, path).is_ok(), "{path}");
        }
        t.confine
            .open(&t.cwd, "new/dir/x.txt", Access::Create)
            .unwrap();
        assert!(t.cwd.join("new/dir/x.txt").is_file());
    }

    #[test]
    fn paths_outside_cannot() {
        let t = tree();
        let absolute = |path: &str| t.root.join(path).display().to_string();
        let paths = [
            "../outside/secret.txt".to_string(),
            "sub/../../outside/secret.txt".to_string(),
            absolute("outside/secret.txt"),
            absolute("proj-evil/secret.txt"),
            "link-out".to_string(),
            "link-dir/secret.txt".to_string(),
            "loop".to_string(),
            ".mh/key".to_string(),
            "link-mh/key".to_string(),
        ];
        for path in &paths {
            for access in [Access::Read, Access::Change, Access::Create] {
                let opened = t.confine.open(&t.cwd, path, access);
                assert!(opened.is_err(), "{path} was opened");
            }
        }
        for path in [
            "..",
            "../outside",
            "link-dir",
            ".mh",
            "link-mh",
            "a.txt",
            "/",
        ] {
            assert!(t.confine.open_dir(&t.cwd, path).is_err(), "{path}");
        }
        for path in [
            "dangling",
            "link-dir/new.txt",
            ".mh/new",
            "no/../../outside/new.txt",
        ] {
            let opened = t.confine.open(&t.cwd, path, Access::Create);
            assert!(opened.is_err(), "{path} was created");
        }
        assert!(!t.root.join("outside/new.txt").exists());
        assert!(!t.cwd.join(".mh/new").exists());
    }

    #[test]
    fn another_spelling_does_not_reach_the_directories_of_mh() {
        let t = tree();
        let opened = t.confine.open(&t.cwd, ".MH/key", Access::Create);
        // A file system that keeps case apart makes a different directory here.
        if let Ok(file) = opened {
            assert_eq!(file.metadata().unwrap().len(), 0);
        }
        let key = fs::read_to_string(t.cwd.join(".mh/key")).unwrap();
        assert_eq!(key, "secret");
    }

    /// `/System/Volumes/Data` holds the same directories as `/`, without a symlink.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_firmlink_does_not_reach_the_directories_of_mh() {
        let t = tree();
        let alias = |path: &str| format!("/System/Volumes/Data{}/{path}", t.cwd.display());
        let root = Path::new("/");
        let opened = t.confine.open(root, &alias("a.txt"), Access::Read);
        assert!(opened.is_ok(), "the alias does not work here: {opened:?}");
        for (path, access) in [
            (".mh/key", Access::Read),
            (".mh/new", Access::Create),
            (".mh/new/deep", Access::Create),
        ] {
            let error = t.confine.open(root, &alias(path), access).unwrap_err();
            assert!(error.to_string().contains("mh itself"), "{path}: {error}");
        }
        assert!(t.confine.open_dir(root, &alias(".mh")).is_err());
        assert!(!t.cwd.join(".mh/new").exists());
    }

    #[test]
    fn only_regular_files_are_opened() {
        let t = tree();
        rustix::fs::mknodat(
            rustix::fs::CWD,
            t.cwd.join("fifo"),
            rustix::fs::FileType::Fifo,
            Mode::from_raw_mode(0o600),
            0,
        )
        .ok();
        for path in ["sub", ".", "fifo"] {
            assert!(
                t.confine.open(&t.cwd, path, Access::Read).is_err(),
                "{path}"
            );
        }
    }

    /// What happens when a directory becomes a symlink after the check.
    #[test]
    fn the_open_itself_refuses_symlinks() {
        let t = tree();
        let root = open_root(&t.cwd).unwrap();
        for path in ["link-dir/secret.txt", "link-out", "link-in", "link-mh/key"] {
            let opened = open_at(&root, Path::new(path), OFlags::RDONLY);
            assert!(opened.is_err(), "{path}");
        }
        assert!(open_at(&root, Path::new("sub/deep/c.txt"), OFlags::RDONLY).is_ok());
        assert!(open_at(&root, Path::new("../outside"), OFlags::RDONLY).is_err());
        symlink("proj", t.root.join("proj-link")).unwrap();
        assert!(open_root(&t.root.join("proj-link")).is_err());
    }

    #[test]
    fn files_are_found_and_removed_only_inside() {
        let t = tree();
        let locate = |path: &str| t.confine.locate(&t.cwd, path);
        assert_eq!(locate("a.txt").unwrap(), Path::new("a.txt"));
        assert_eq!(
            locate("sub/../sub/deep/c.txt").unwrap(),
            Path::new("sub/deep/c.txt")
        );
        // A file that is gone, as git knows it.
        assert_eq!(locate("sub/gone.txt").unwrap(), Path::new("sub/gone.txt"));
        assert_eq!(locate("link-in").unwrap(), Path::new("a.txt"));
        for outside in [
            "../outside/secret.txt",
            "link-out",
            "link-dir/secret.txt",
            "dangling",
        ] {
            let error = locate(outside).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::PermissionDenied, "{outside}");
        }

        // A link is removed, and not the file that it points at.
        t.confine.remove(&t.cwd, "link-out").unwrap();
        assert!(t.root.join("outside/secret.txt").exists());
        assert!(fs::symlink_metadata(t.cwd.join("link-out")).is_err());
        t.confine.remove(&t.cwd, "sub/deep/c.txt").unwrap();
        assert!(!t.cwd.join("sub/deep/c.txt").exists());
        for outside in ["../outside/secret.txt", "link-dir/secret.txt"] {
            let error = t.confine.remove(&t.cwd, outside).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::PermissionDenied, "{outside}");
        }
        assert!(t.root.join("outside/secret.txt").exists());
        let missing = t.confine.remove(&t.cwd, "nothing.txt").unwrap_err();
        assert_eq!(missing.kind(), ErrorKind::NotFound);
    }
}
