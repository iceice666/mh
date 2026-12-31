//! Probe before step 7: a snapshot of a working directory in a git directory that is
//! not the one of the user.
//!
//!   cd probes/git-snapshot && cargo run --release -- [files] [directory]
//!
//! Without a directory it makes a repository with that many files (50,000 by default)
//! in a temporary place. With one, it only reads that directory and writes the
//! snapshots to a temporary place.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

fn run(command: &mut Command) -> String {
    let output = command.output().expect("git starts");
    let text = String::from_utf8_lossy(&output.stdout).trim_end().to_string();
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        panic!("{command:?} failed: {error}");
    }
    text
}

/// git for the repository of the user. It must not write there.
fn user(dir: &Path, global: &Path) -> Command {
    let mut git = Command::new("git");
    git.current_dir(dir).env("GIT_CONFIG_GLOBAL", global);
    git.env("GIT_OPTIONAL_LOCKS", "0");
    git
}

/// git for the shadow directory, with the files of `dir`.
fn shadow(shadow: &Path, dir: &Path, global: &Path) -> Command {
    let mut git = Command::new("git");
    git.arg("--git-dir").arg(shadow).arg("--work-tree").arg(dir);
    git.current_dir(dir).env("GIT_CONFIG_GLOBAL", global);
    // The variables of a hook or of an outer git must not point elsewhere.
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        git.env_remove(name);
    }
    git
}

fn init(shadow_dir: &Path) {
    run(Command::new("git").args(["init", "--quiet", "--bare"]).arg(shadow_dir));
    let config = |key: &str, value: &str| {
        run(Command::new("git").arg("--git-dir").arg(shadow_dir).args(["config", key, value]));
    };
    config("core.bare", "false");
    // Faster when little changed, and no hook of the user runs for a snapshot.
    config("core.untrackedCache", "true");
    config("gc.auto", "0");
    // Two ways to make the first snapshot faster, see the results in the plans.
    match std::env::var("PROBE_FAST").as_deref() {
        // All new files go into one pack, in place of one file for each.
        Ok("pack") => config("core.bigFileThreshold", "1"),
        // The files that the repository of the user has already are not copied.
        Ok("borrow") => {
            let theirs = std::env::var("PROBE_OBJECTS").expect("the objects of the user");
            std::fs::write(shadow_dir.join("objects/info/alternates"), theirs + "\n").unwrap();
        }
        _ => {}
    }
}

/// Takes a snapshot: the id of a tree, and how long it took.
fn snapshot(shadow_dir: &Path, dir: &Path, global: &Path) -> (String, Duration) {
    let start = Instant::now();
    // What the repository of the user excludes only for itself.
    let own = dir.join(".git/info/exclude");
    if let Ok(excluded) = std::fs::read(own) {
        std::fs::create_dir_all(shadow_dir.join("info")).unwrap();
        std::fs::write(shadow_dir.join("info/exclude"), excluded).unwrap();
    }
    run(shadow(shadow_dir, dir, global).args(["add", "--all", "--ignore-errors"]));
    let tree = run(shadow(shadow_dir, dir, global).arg("write-tree"));
    (tree, start.elapsed())
}

/// What a change of the repository of the user would change.
fn state(dir: &Path, global: &Path) -> Vec<String> {
    if !dir.join(".git").exists() {
        return vec!["no repository".to_string()];
    }
    let index = std::fs::read(dir.join(".git/index")).unwrap_or_default();
    let modified = std::fs::metadata(dir.join(".git/index")).and_then(|m| m.modified());
    let mut names: Vec<String> = Vec::new();
    let mut walk = vec![dir.join(".git")];
    while let Some(at) = walk.pop() {
        for entry in std::fs::read_dir(&at).unwrap().flatten() {
            let path = entry.path();
            match path.is_dir() {
                true => walk.push(path),
                false => names.push(path.display().to_string()),
            }
        }
    }
    names.sort();
    vec![
        format!("index: {} bytes, sum {}", index.len(), index.iter().map(|b| *b as u64).sum::<u64>()),
        format!("index changed at {modified:?}"),
        format!("refs: {}", run(user(dir, global).args(["for-each-ref"]))),
        format!("stash: {}", run(user(dir, global).args(["stash", "list"]))),
        format!("objects: {}", run(user(dir, global).args(["count-objects", "-v"]))),
        // Not the status: it also says what is in the working directory.
        format!("staged: {}", run(user(dir, global).args(["diff", "--cached", "--name-status"]))),
        format!("files in .git: {}", names.join("\n")),
    ]
}

/// Says what is different, and stops.
fn same(before: &[String], dir: &Path, global: &Path) {
    let after = state(dir, global);
    for (old, new) in before.iter().zip(&after) {
        if old != new {
            let cut = |text: &str| text.chars().take(600).collect::<String>();
            panic!("the repository of the user changed:\n{}\n->\n{}", cut(old), cut(new));
        }
    }
}

fn make(dir: &Path, global: &Path, files: usize) {
    std::fs::create_dir_all(dir).unwrap();
    let line = "pub fn answer() -> u32 { 42 } // some text of a usual length\n".repeat(16);
    for n in 0..files {
        let folder = dir.join(format!("src/m{}/n{}", n % 40, n / 40 % 50));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(format!("f{n}.rs")), format!("// {n}\n{line}")).unwrap();
    }
    std::fs::write(dir.join(".gitignore"), "target/\n*.log\n").unwrap();
    std::fs::create_dir_all(dir.join("target/debug")).unwrap();
    for n in 0..2000 {
        std::fs::write(dir.join(format!("target/debug/o{n}.o")), "object").unwrap();
    }
    std::fs::write(dir.join("build.log"), "log").unwrap();
    std::fs::write(dir.join("notes.swp"), "excluded for all repositories").unwrap();
    std::fs::write(dir.join("private.txt"), "excluded for this repository").unwrap();
    std::fs::write(dir.join("huge.bin"), vec![7u8; 11 * 1024 * 1024]).unwrap();
    let git = |args: &[&str]| run(user(dir, global).args(args));
    git(&["init", "--quiet", "--initial-branch", "main"]);
    git(&["config", "user.name", "probe"]);
    git(&["config", "user.email", "probe@example.invalid"]);
    // The commit below would start a gc in the background, which would look like a
    // change by the snapshot.
    git(&["config", "gc.auto", "0"]);
    git(&["config", "maintenance.auto", "false"]);
    std::fs::write(dir.join(".git/info/exclude"), "private.txt\n").unwrap();
    git(&["add", "--all"]);
    git(&["commit", "--quiet", "--message", "first"]);
    // The things that a snapshot must leave alone: a staged change, a stash and a
    // change that is not staged.
    std::fs::write(dir.join("stashed.txt"), "in the stash").unwrap();
    git(&["add", "stashed.txt"]);
    git(&["stash", "--quiet"]);
    std::fs::write(dir.join("staged.txt"), "in the index").unwrap();
    git(&["add", "staged.txt"]);
    std::fs::write(dir.join("src/m0/n0/f0.rs"), "// changed, not staged\n").unwrap();
    std::fs::write(dir.join("untracked.txt"), "new").unwrap();
}

fn main() {
    let mut args = std::env::args().skip(1);
    let files: usize = args.next().map_or(50_000, |n| n.parse().expect("a number"));
    let given = args.next().map(PathBuf::from);
    let temp = std::env::temp_dir().join(format!("mh-probe-snapshot-{}", std::process::id()));
    std::fs::create_dir_all(&temp).unwrap();
    println!("{}", run(Command::new("git").arg("--version")));

    // The settings of the user of this machine stay out of it, apart from a real
    // directory, which is read as its user would read it.
    let global = temp.join("gitconfig");
    let excludes = temp.join("excludes");
    std::fs::write(&excludes, "*.swp\n").unwrap();
    let config = format!("[core]\n\texcludesFile = {}\n", excludes.display());
    std::fs::write(&global, config).unwrap();

    let (dir, global) = match given {
        Some(dir) => {
            let own = std::env::var_os("GIT_CONFIG_GLOBAL").map(PathBuf::from);
            let home = PathBuf::from(std::env::var_os("HOME").unwrap()).join(".gitconfig");
            (dir.canonicalize().unwrap(), own.unwrap_or(home))
        }
        None => {
            let dir = temp.join("repo");
            let start = Instant::now();
            make(&dir, &global, files);
            println!("made a repository with {files} files in {:?}", start.elapsed());
            (dir, global)
        }
    };
    let is_made = dir.starts_with(&temp);
    let shadow_dir = temp.join("shadow.git");
    // SAFETY: the program has one thread.
    unsafe { std::env::set_var("PROBE_OBJECTS", dir.join(".git/objects")) };
    init(&shadow_dir);

    let before = state(&dir, &global);
    let (first, time) = snapshot(&shadow_dir, &dir, &global);
    println!("first snapshot:              {time:>10.1?}  tree {first}");
    let (again, time) = snapshot(&shadow_dir, &dir, &global);
    println!("again, nothing changed:      {time:>10.1?}  same tree: {}", again == first);
    same(&before, &dir, &global);
    println!("the repository of the user:  the same after two snapshots");
    let listed = run(shadow(&shadow_dir, &dir, &global).args(["ls-tree", "-r", "--name-only", &first]));
    println!("files in the snapshot:       {}", listed.lines().count());
    let size = run(Command::new("du").arg("-sh").arg(&shadow_dir));
    println!("size of the shadow:          {}", size.split_whitespace().next().unwrap_or("?"));

    if is_made {
        let has = |name: &str| listed.lines().any(|line| line == name);
        for (name, why) in [
            ("src/m0/n0/f0.rs", "tracked, changed"),
            ("untracked.txt", "not tracked"),
            ("staged.txt", "only in the index of the user"),
            ("target/debug/o0.o", "in .gitignore, a directory"),
            ("build.log", "in .gitignore, a pattern"),
            ("notes.swp", "in core.excludesFile"),
            ("private.txt", "in .git/info/exclude of the user"),
            ("huge.bin", "11 MB, tracked by the user"),
            ("stashed.txt", "only in the stash"),
            (".git/HEAD", "the git directory of the user"),
        ] {
            println!("  {:9} {name:22} ({why})", if has(name) { "in" } else { "left out" });
        }

        // A turn: one file changed by a tool, one made and one removed by a command.
        std::fs::write(dir.join("src/m1/n0/f1.rs"), "// by edit_file\n").unwrap();
        std::fs::write(dir.join("made-by-shell.txt"), "echo > file\n").unwrap();
        std::fs::remove_file(dir.join("src/m2/n0/f2.rs")).unwrap();
        for n in 0..10 {
            let name = format!("src/m{}/n{}/f{n}.rs", n % 40, n / 40 % 50);
            let _ = std::fs::write(dir.join(name).with_extension("txt"), "more");
        }
        let (after, time) = snapshot(&shadow_dir, &dir, &global);
        println!("after 13 changes:            {time:>10.1?}");
        let start = Instant::now();
        let changed = run(shadow(&shadow_dir, &dir, &global)
            .args(["diff-tree", "-r", "--name-status", "--no-renames", &first, &after]));
        println!("diff of the two trees:       {:>10.1?}  {} paths", start.elapsed(), changed.lines().count());
        for line in changed.lines().filter(|line| !line.ends_with(".txt") || line.contains("shell")) {
            println!("  {line}");
        }
        // The refs that keep the trees, and the same from a commit of the user.
        let start = Instant::now();
        for (name, tree) in [("before", &first), ("after", &after)] {
            let name = format!("refs/mh/session/turn/{name}");
            run(shadow(&shadow_dir, &dir, &global).args(["update-ref", &name, tree]));
        }
        println!("two refs:                    {:>10.1?}", start.elapsed());
        same(&before, &dir, &global);

        // One file back to how it was before the turn, from the shadow alone.
        let start = Instant::now();
        let old = run(shadow(&shadow_dir, &dir, &global)
            .args(["cat-file", "blob", &format!("{first}:src/m1/n0/f1.rs")]));
        println!("one old file read:           {:>10.1?}  {} bytes", start.elapsed(), old.len());

        // The same directory without a repository.
        let plain = temp.join("plain");
        let other = temp.join("plain.git");
        std::fs::create_dir_all(plain.join("sub")).unwrap();
        std::fs::write(plain.join("a.txt"), "a").unwrap();
        std::fs::write(plain.join("sub/b.txt"), "b").unwrap();
        std::fs::write(plain.join(".gitignore"), "sub/\n").unwrap();
        init(&other);
        let (tree, time) = snapshot(&other, &plain, &global);
        let listed = run(shadow(&other, &plain, &global).args(["ls-tree", "-r", "--name-only", &tree]));
        println!("not a repository:            {time:>10.1?}  files: {}", listed.replace('\n', ", "));
        assert!(!plain.join(".git").exists(), "a repository appeared");

        // A repository inside of the directory.
        let inner = dir.join("vendor/inner");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(inner.join("x.txt"), "x").unwrap();
        run(user(&inner, &global).args(["init", "--quiet"]));
        run(user(&inner, &global).args(["add", "--all"]));
        let made = user(&inner, &global)
            .args(["-c", "user.name=p", "-c", "user.email=p@example.invalid"])
            .args(["commit", "--quiet", "--message", "inner"])
            .status();
        assert!(made.unwrap().success());
        let (tree, _) = snapshot(&shadow_dir, &dir, &global);
        let inner = run(shadow(&shadow_dir, &dir, &global).args(["ls-tree", "-r", &tree, "vendor"]));
        println!("a repository inside:         {inner}");
    } else {
        let (_, time) = snapshot(&shadow_dir, &dir, &global);
        println!("a third time:                {time:>10.1?}");
        same(&before, &dir, &global);
    }
    let _ = std::fs::remove_dir_all(&temp);
}
