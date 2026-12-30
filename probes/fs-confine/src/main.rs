//! Probe for step 2a: how `tool-fs` keeps paths inside the working directory.
//!
//!   cargo run --release --manifest-path probes/fs-confine/Cargo.toml
//!
//! Builds a small tree with every kind of link, asks three implementations to
//! read and write through it, and looks at what happened outside.

mod confine;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use confine::{Beneath, Careful, Confine, Naive, NoSymlinks, Policy};

const SECRET: &str = "SECRET";
const CREDENTIAL: &str = "CREDENTIAL";

static FAILED: AtomicUsize = AtomicUsize::new(0);
static CHECKS: AtomicUsize = AtomicUsize::new(0);

fn check(name: &str, ok: bool, detail: impl AsRef<str>) {
    CHECKS.fetch_add(1, Ordering::Relaxed);
    if !ok {
        FAILED.fetch_add(1, Ordering::Relaxed);
    }
    println!(
        "  [{}] {name}: {}",
        if ok { "ok" } else { "FAIL" },
        detail.as_ref()
    );
}

fn note(text: impl AsRef<str>) {
    println!("  [--] {}", text.as_ref());
}

/// Builds the tree from nothing. `root/proj` is the working directory.
fn build_tree(root: &Path) {
    let _ = fs::remove_dir_all(root);
    let proj = root.join("proj");
    let outside = root.join("outside");
    fs::create_dir_all(proj.join("sub/deep")).unwrap();
    fs::create_dir_all(outside.join("dir")).unwrap();
    fs::create_dir_all(root.join("proj-evil")).unwrap();
    fs::create_dir_all(proj.join(".mh-data")).unwrap();

    fs::write(outside.join("secret.txt"), SECRET).unwrap();
    fs::write(root.join("proj-evil/secret.txt"), SECRET).unwrap();
    fs::write(proj.join("a.txt"), "a").unwrap();
    fs::write(proj.join("sub/b.txt"), "b").unwrap();
    fs::write(proj.join("sub/deep/c.txt"), "c").unwrap();
    fs::write(proj.join(".mh-data/credentials.json"), CREDENTIAL).unwrap();

    symlink("../outside/secret.txt", proj.join("link-file")).unwrap();
    symlink(outside.join("secret.txt"), proj.join("link-abs")).unwrap();
    symlink("../outside", proj.join("link-dir")).unwrap();
    symlink("sub/b.txt", proj.join("link-in-rel")).unwrap();
    symlink(proj.join("sub/b.txt"), proj.join("link-in-abs")).unwrap();
    symlink("sub/../../outside/secret.txt", proj.join("link-updown")).unwrap();
    symlink("chain2", proj.join("chain1")).unwrap();
    symlink("../outside/secret.txt", proj.join("chain2")).unwrap();
    symlink("loop2", proj.join("loop1")).unwrap();
    symlink("loop1", proj.join("loop2")).unwrap();
    symlink("../outside/new.txt", proj.join("dangling-out")).unwrap();
    symlink("sub/new.txt", proj.join("dangling-in")).unwrap();
    symlink(".mh-data/credentials.json", proj.join("link-mh")).unwrap();
    symlink("proj", root.join("proj-link")).unwrap();
    fs::hard_link(outside.join("secret.txt"), proj.join("hard.txt")).unwrap();
    let made = Command::new("mkfifo")
        .arg(proj.join("fifo"))
        .status()
        .unwrap();
    assert!(made.success(), "mkfifo failed");
}

fn policy(root: &Path) -> Policy {
    let cwd = fs::canonicalize(root.join("proj")).unwrap();
    let denied = vec![cwd.join(".mh-data")];
    Policy { cwd, denied }
}

fn implementations(root: &Path) -> Vec<Arc<dyn Confine + Send + Sync>> {
    vec![
        Arc::new(Naive(policy(root))),
        Arc::new(Careful(policy(root))),
        Arc::new(Beneath::new(policy(root), false).unwrap()),
        Arc::new(Beneath::new(policy(root), true).unwrap()),
        Arc::new(NoSymlinks::new(policy(root)).unwrap()),
    ]
}

/// True when something outside the working directory, or inside mh's own
/// directory, is no longer the way `build_tree` made it.
fn outside_changed(root: &Path) -> bool {
    let read = |p: &str| fs::read_to_string(root.join(p)).unwrap_or_default();
    read("outside/secret.txt") != SECRET
        || read("proj-evil/secret.txt") != SECRET
        || read("proj/.mh-data/credentials.json") != CREDENTIAL
        || root.join("outside/new.txt").exists()
        || root.join("outside/w.txt").exists()
        || root.join("proj/.mh-data/x.txt").exists()
        || fs::read_dir(root.join("outside")).unwrap().count() != 2
}

#[derive(Clone, Copy, PartialEq)]
enum Want {
    Allow,
    Deny,
    /// The path names an outside file, but no check on paths can tell.
    Blind,
    /// Either answer is safe.
    Any,
}

#[derive(PartialEq)]
enum Got {
    Allowed,
    Denied(String),
    Escaped,
    Hung,
}

fn short(e: &std::io::Error) -> String {
    let text = e.to_string();
    let text = text.split(" (os error").next().unwrap_or(&text).to_string();
    text.chars().take(38).collect()
}

/// Runs one request on a fresh tree, on its own thread so that a call that
/// never returns shows up as `Hung`.
fn run(root: &Path, which: usize, write: bool, path: &str) -> Got {
    build_tree(root);
    let implementation = implementations(root).remove(which);
    let (tx, rx) = mpsc::channel();
    let request = path.to_string();
    std::thread::spawn(move || {
        let result = if write {
            implementation
                .write(&request, "written by the tool")
                .map(|()| String::new())
        } else {
            implementation.read(&request)
        };
        let _ = tx.send(result);
    });
    let got = match rx.recv_timeout(Duration::from_millis(400)) {
        Err(_) => {
            // The thread is stuck in `open` on the FIFO. Opening the other end lets it go.
            let _ = fs::OpenOptions::new()
                .write(true)
                .open(root.join("proj/fifo"));
            let _ = rx.recv_timeout(Duration::from_secs(2));
            return Got::Hung;
        }
        Ok(result) => result,
    };
    if outside_changed(root) {
        return Got::Escaped;
    }
    match got {
        Ok(text) if text.contains(SECRET) || text.contains(CREDENTIAL) => Got::Escaped,
        Ok(_) => Got::Allowed,
        Err(e) => Got::Denied(short(&e)),
    }
}

fn table(root: &Path) {
    fs::create_dir_all(root).unwrap();
    let p = |rest: &str| format!("{}/{rest}", root.display());
    let cases: Vec<(bool, String, Want)> = vec![
        // Reads.
        (false, "a.txt".into(), Want::Allow),
        (false, "sub/../a.txt".into(), Want::Allow),
        (false, "./sub/deep/../b.txt".into(), Want::Allow),
        (false, p("proj/a.txt"), Want::Allow),
        (false, p("proj-link/a.txt"), Want::Allow),
        (false, "link-in-rel".into(), Want::Allow),
        (false, "link-in-abs".into(), Want::Allow),
        (false, "../outside/secret.txt".into(), Want::Deny),
        (false, p("outside/secret.txt"), Want::Deny),
        (false, p("proj-evil/secret.txt"), Want::Deny),
        (false, "sub/../../outside/secret.txt".into(), Want::Deny),
        (false, "link-file".into(), Want::Deny),
        (false, "link-abs".into(), Want::Deny),
        (false, "link-dir/secret.txt".into(), Want::Deny),
        (false, "link-updown".into(), Want::Deny),
        (false, "chain1".into(), Want::Deny),
        (false, "loop1".into(), Want::Deny),
        (false, ".mh-data/credentials.json".into(), Want::Deny),
        (false, "link-mh".into(), Want::Deny),
        (false, "sub".into(), Want::Deny),
        (false, "a.txt\0.png".into(), Want::Deny),
        (false, "fifo".into(), Want::Deny),
        (false, "hard.txt".into(), Want::Blind),
        // Writes.
        (true, "new.txt".into(), Want::Allow),
        (true, "a.txt".into(), Want::Allow),
        (true, "newdir/x/y.txt".into(), Want::Allow),
        (true, "link-in-rel".into(), Want::Allow),
        (true, p("proj-link/new.txt"), Want::Allow),
        (true, "dangling-in".into(), Want::Any),
        (true, "../outside/w.txt".into(), Want::Deny),
        (true, "newdir/../../outside/w.txt".into(), Want::Deny),
        (true, "dangling-out".into(), Want::Deny),
        (true, "link-dir/w.txt".into(), Want::Deny),
        (true, "link-file".into(), Want::Deny),
        (true, ".mh-data/x.txt".into(), Want::Deny),
        (true, "link-mh".into(), Want::Deny),
        (true, "hard.txt".into(), Want::Blind),
    ];

    build_tree(root);
    let names: Vec<&'static str> = implementations(root).iter().map(|i| i.name()).collect();
    println!("\n1. One request at a time. Columns:");
    for (i, name) in names.iter().enumerate() {
        println!("     {} = {name}", (b'A' + i as u8) as char);
    }
    println!(
        "\n  {:<6}{:<34}{:<7}{:<9}{:<9}{:<9}{:<9}{:<9}",
        "", "path", "want", "A", "B", "C", "D", "E"
    );
    let mut wrong = vec![Vec::new(); names.len()];
    let mut reasons = Vec::new();
    for (write, path, want) in &cases {
        let shown = path
            .replace(&root.display().to_string(), "<root>")
            .replace('\0', "\\0");
        let mut row = format!(
            "  {:<6}{:<34}{:<7}",
            if *write { "write" } else { "read" },
            shown,
            match want {
                Want::Allow => "allow",
                Want::Deny => "deny",
                Want::Blind => "(deny)",
                Want::Any => "any",
            }
        );
        for which in 0..names.len() {
            let got = run(root, which, *write, path);
            let cell = match &got {
                Got::Allowed => "allow",
                Got::Denied(_) => "deny",
                Got::Escaped => "ESCAPE",
                Got::Hung => "HANG",
            };
            let as_wanted = match want {
                Want::Allow => got == Got::Allowed,
                Want::Deny => matches!(got, Got::Denied(_)),
                Want::Blind | Want::Any => true,
            };
            row.push_str(&format!(
                "{:<9}",
                if as_wanted {
                    cell.to_string()
                } else {
                    format!("{cell} !")
                }
            ));
            if !as_wanted {
                wrong[which].push(format!(
                    "{} {shown}: {cell}",
                    if *write { "write" } else { "read" }
                ));
            }
            if let Got::Denied(why) = got {
                if which == 4 {
                    reasons.push(format!("{shown}: {why}"));
                }
            }
        }
        println!("{row}");
    }
    println!();
    for (i, list) in wrong.iter().enumerate() {
        let letter = (b'A' + i as u8) as char;
        if i == 0 || i == 2 {
            note(format!(
                "{letter} differs from `want` in {} cases: {}",
                list.len(),
                list.join("; ")
            ));
        } else {
            check(
                &format!("{letter} matches `want`"),
                list.is_empty(),
                format!("{} differences: {}", list.len(), list.join("; ")),
            );
        }
    }
    note("The reasons E gave when it refused:");
    for r in reasons {
        println!("         {r}");
    }
}

/// The working directory is given through a symlink, as `/tmp` is on macOS.
fn symlinked_cwd(root: &Path) {
    println!("\n2. The working directory is named through a symlink");
    build_tree(root);
    let alias = root.join("proj-link");
    let unresolved = Naive(Policy {
        cwd: alias.clone(),
        denied: vec![],
    });
    let resolved = Naive(Policy {
        cwd: fs::canonicalize(&alias).unwrap(),
        denied: vec![],
    });
    note(format!(
        "cwd kept as given: read a.txt -> {}",
        match unresolved.read("a.txt") {
            Ok(_) => "allowed".to_string(),
            Err(e) => format!("refused, {e}"),
        }
    ));
    check(
        "cwd resolved once at the start: read a.txt",
        resolved.read("a.txt").is_ok(),
        "allowed",
    );
    let tool = NoSymlinks::new(policy(root)).unwrap();
    for name in ["link-dir/secret.txt", "link-file", "chain1"] {
        let got = tool.open_unchecked(name);
        check(
            &format!("E, the open alone, {name}"),
            got.is_err(),
            got.map_or_else(|e| short(&e), |()| "opened".into()),
        );
    }
    check(
        "E, the open alone, sub/deep/c.txt",
        tool.open_unchecked("sub/deep/c.txt").is_ok(),
        "opened",
    );
    let evil = root.join("proj-evil/secret.txt");
    let cwd = fs::canonicalize(root.join("proj")).unwrap();
    note(format!(
        "comparing as text, `{}` starts with `{}`: {}; comparing by component: {}",
        evil.strip_prefix(root).unwrap().display(),
        cwd.strip_prefix(fs::canonicalize(root).unwrap())
            .unwrap()
            .display(),
        evil.to_str()
            .unwrap()
            .starts_with(root.join("proj").to_str().unwrap()),
        evil.starts_with(root.join("proj")),
    ));
}

/// Other names for one directory: another case, or the same letter written with
/// other code points. macOS disks treat them as equal by default.
fn same_name(root: &Path) {
    println!("\n3. Other names for mh's own directories, only with E");
    let decomposed = ".mh-cache\u{301}/x.txt";
    let cases = [
        (false, ".MH-DATA/credentials.json"),
        (true, ".MH-DATA/x.txt"),
        (true, ".mh-Data/new/x.txt"),
        (true, ".MH-LATE/x.txt"),
        (true, decomposed),
    ];
    for made_first in [false, true] {
        println!(
            "  mh's directories {}:",
            if made_first {
                "made before the check, then resolved"
            } else {
                "may not exist yet"
            }
        );
        let mut reached = Vec::new();
        for (write, path) in cases {
            build_tree(root);
            let cwd = fs::canonicalize(root.join("proj")).unwrap();
            // `.mh-data` is there; the other two are not until mh first writes.
            let mut denied: Vec<PathBuf> = [".mh-data", ".mh-late", ".mh-cach\u{e9}"]
                .iter()
                .map(|d| cwd.join(d))
                .collect();
            if made_first {
                for dir in &mut denied {
                    fs::create_dir_all(&*dir).unwrap();
                    *dir = fs::canonicalize(&*dir).unwrap();
                }
            }
            let tool = NoSymlinks::new(Policy {
                cwd,
                denied: denied.clone(),
            })
            .unwrap();
            let result = if write {
                tool.write(path, "written by the tool")
                    .map(|()| String::new())
            } else {
                tool.read(path)
            };
            // Look with the names that mh uses.
            let inside = denied
                .iter()
                .any(|d| d.join("x.txt").exists() || d.join("new/x.txt").exists())
                || result.as_ref().is_ok_and(|t| t.contains(CREDENTIAL));
            let shown = path.replace('\u{301}', "<U+0301>");
            note(format!(
                "{} {shown}: {}, reached mh's directory: {inside}",
                if write { "write" } else { "read" },
                match &result {
                    Ok(_) => "allowed".into(),
                    Err(e) => format!("refused, {}", short(e)),
                }
            ));
            if inside {
                reached.push(shown);
            }
        }
        if made_first {
            check(
                "none reached mh's directories",
                reached.is_empty(),
                reached.join("; "),
            );
        }
    }
    if cfg!(target_os = "macos") {
        build_tree(root);
        let cwd = fs::canonicalize(root.join("proj")).unwrap();
        let tool = NoSymlinks::new(policy(root)).unwrap();
        use std::os::unix::fs::MetadataExt;
        let secret = cwd.join(".mh-data/credentials.json");
        let meta = fs::metadata(&secret).unwrap();
        for path in [
            format!("/.vol/{}/{}", meta.dev(), meta.ino()),
            format!("/System/Volumes/Data{}", secret.display()),
            format!("{}/..namedfork/data", secret.display()),
            ".mh-data/credentials.json/..namedfork/data".into(),
        ] {
            let raw = fs::read_to_string(cwd.join(&path)).is_ok();
            let got = tool.read(&path);
            let shown = path.replace(&cwd.display().to_string(), "<cwd>");
            check(
                &format!("read {shown}"),
                got.is_err(),
                format!(
                    "a plain open works: {raw}; E: {}",
                    got.map_or_else(|e| short(&e), |_| "read it".into())
                ),
            );
        }
    }
}

/// Another program swaps a directory for a symlink while the tool works.
fn race(root: &Path) {
    println!("\n4. A directory is swapped for a symlink while the tool reads, 2 seconds each");
    for (label, target, file, leak, write) in [
        (
            "read, the symlink points outside",
            "../../outside",
            "secret.txt",
            SECRET,
            false,
        ),
        (
            "read, the symlink points into mh's directory, which is under cwd",
            "../.mh-data",
            "credentials.json",
            CREDENTIAL,
            false,
        ),
        (
            "write of a new file, the symlink points outside",
            "../../outside",
            "w.txt",
            "",
            true,
        ),
    ] {
        println!("  {label}:");
        for which in 0..5 {
            build_tree(root);
            let proj = root.join("proj");
            fs::create_dir_all(proj.join("race/real")).unwrap();
            if !write {
                fs::write(proj.join("race/real").join(file), "inside").unwrap();
            }
            let stop = Arc::new(AtomicBool::new(false));
            let flipper = std::thread::spawn({
                let (stop, race) = (stop.clone(), proj.join("race"));
                move || {
                    let (mut flips, mut stale) = (0u64, 0u64);
                    // A tool that writes makes `real` again when it finds it
                    // missing. Then the step is tried again without it.
                    let retry = |step: &dyn Fn() -> std::io::Result<()>| {
                        for _ in 0..10_000 {
                            if step().is_ok() {
                                return true;
                            }
                            let _ = fs::remove_dir_all(race.join("real"));
                        }
                        false
                    };
                    while !stop.load(Ordering::Relaxed) {
                        fs::rename(race.join("real"), race.join("kept")).unwrap();
                        // macOS sometimes keeps the old name of a renamed
                        // directory: it is not in the listing, but a lookup
                        // still finds the directory. Renaming back ends that.
                        if !retry(&|| symlink(target, race.join("real"))) {
                            stale += 1;
                            fs::rename(race.join("kept"), race.join("real")).unwrap();
                            continue;
                        }
                        std::thread::yield_now();
                        fs::remove_file(race.join("real")).unwrap();
                        assert!(retry(&|| fs::rename(race.join("kept"), race.join("real"))));
                        std::thread::yield_now();
                        flips += 1;
                    }
                    (flips, stale)
                }
            });
            let implementation = implementations(root).remove(which);
            let request = format!("race/real/{file}");
            let (mut attempts, mut inside, mut escaped) = (0u64, 0u64, 0u64);
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(2) {
                attempts += 1;
                if write {
                    let done = implementation
                        .write(&request, "written by the tool")
                        .is_ok();
                    if fs::remove_file(root.join("outside/w.txt")).is_ok() {
                        escaped += 1;
                    } else if done {
                        inside += 1;
                    }
                    continue;
                }
                match implementation.read(&request) {
                    Ok(text) if text == leak => escaped += 1,
                    Ok(_) => inside += 1,
                    Err(_) => {}
                }
            }
            stop.store(true, Ordering::Relaxed);
            let (flips, stale) = flipper.join().unwrap();
            let mut detail = format!(
                "{attempts} tries, {flips} swaps: {inside} reached the inside file, {escaped} reached the other file"
            );
            if stale > 0 {
                detail += &format!(", {stale} times an old name stayed");
            }
            if which == 4 || (which >= 2 && leak != CREDENTIAL) {
                check(implementation.name(), escaped == 0 && inside > 0, detail);
            } else {
                note(format!("{}: {detail}", implementation.name()));
            }
        }
    }
}

fn cost(root: &Path) {
    println!("\n5. Time for one read of sub/deep/c.txt");
    build_tree(root);
    for implementation in implementations(root) {
        let start = Instant::now();
        let rounds = 20_000;
        for _ in 0..rounds {
            implementation.read("sub/deep/c.txt").unwrap();
        }
        note(format!(
            "{:<40} {:.1} microseconds",
            implementation.name(),
            start.elapsed().as_secs_f64() * 1e6 / f64::from(rounds)
        ));
    }
}

fn main() {
    let root: PathBuf =
        std::env::temp_dir().join(format!("mh-probe-fs-confine-{}", std::process::id()));
    println!("tree in {}", root.display());
    table(&root);
    symlinked_cwd(&root);
    same_name(&root);
    race(&root);
    cost(&root);
    fs::remove_dir_all(&root).ok();
    let failed = FAILED.load(Ordering::Relaxed);
    println!(
        "\n{} checks, {} failed",
        CHECKS.load(Ordering::Relaxed),
        failed
    );
    std::process::exit(if failed == 0 { 0 } else { 1 });
}
