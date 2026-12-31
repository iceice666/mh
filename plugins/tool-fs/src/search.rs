//! `grep` and `glob`: the model looks for text and for names below the working
//! directory. Every file is opened in the same way as `read_file` opens it, so the
//! same paths are refused.

use std::io::{self, BufRead as _, BufReader, Read as _};
use std::path::{Path, PathBuf};

use contract_tools::ToolCx;
use fs_confine::{Access, Confine};
use globset::{GlobBuilder, GlobMatcher};
use ignore::WalkBuilder;
use regex::RegexBuilder;
use serde::Deserialize;

/// The most lines that `grep` returns, and the most names that `glob` returns.
const MAX_MATCHES: usize = 1000;
const MAX_NAMES: usize = 2000;
/// The most characters of a line that fits.
const MAX_LINE: usize = 300;
/// A larger file is not searched.
const MAX_FILE: u64 = 16 * 1024 * 1024;
/// A file with a zero byte this early is not a text.
const LOOK: usize = 8 * 1024;

fn invalid(why: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why.to_string())
}

/// A pattern for paths: `*` stays in one directory, `**` does not.
fn matcher(pattern: &str) -> io::Result<GlobMatcher> {
    let glob = GlobBuilder::new(pattern).literal_separator(true).build();
    Ok(glob.map_err(invalid)?.compile_matcher())
}

/// The files below `start`, as paths from the working directory, sorted. What
/// `.gitignore` leaves out is not there, and neither is the directory of git. Links
/// are not followed: where they point can be outside.
fn files(cwd: &Path, start: &Path) -> Vec<PathBuf> {
    let mut walk = WalkBuilder::new(cwd.join(start));
    walk.hidden(false).follow_links(false).require_git(false);
    walk.filter_entry(|entry| entry.file_name() != ".git");
    walk.sort_by_file_path(Path::cmp);
    let mut found = Vec::new();
    for entry in walk.build().flatten() {
        let is_file = entry.file_type().is_some_and(|kind| kind.is_file());
        if let (true, Ok(path)) = (is_file, entry.path().strip_prefix(cwd)) {
            found.push(path.to_path_buf());
        }
    }
    found
}

/// The directory or the file to search, as a path from the working directory.
fn start(confine: &Confine, cx: &ToolCx, path: Option<&str>) -> io::Result<PathBuf> {
    let start = confine.locate(&cx.cwd, path.unwrap_or("."))?;
    match cx.cwd.join(&start).exists() {
        true => Ok(start),
        false => Err(io::Error::new(
            io::ErrorKind::NotFound,
            "there is no such path",
        )),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grep {
    pattern: String,
    path: Option<String>,
    glob: Option<String>,
    ignore_case: Option<bool>,
}

pub fn grep(confine: &Confine, args: Grep, cx: &ToolCx) -> io::Result<String> {
    let mut pattern = RegexBuilder::new(&args.pattern);
    pattern.case_insensitive(args.ignore_case.unwrap_or(false));
    let pattern = pattern.build().map_err(invalid)?;
    let only = args.glob.as_deref().map(matcher).transpose()?;
    let start = start(confine, cx, args.path.as_deref())?;
    let mut lines = Vec::new();
    'files: for path in files(&cx.cwd, &start) {
        // The pattern is for the name, or for the path from where the search starts.
        let inside = path.strip_prefix(&start).unwrap_or(&path);
        let name = path.file_name().map(Path::new).unwrap_or(&path);
        if only
            .as_ref()
            .is_some_and(|only| !only.is_match(inside) && !only.is_match(name))
        {
            continue;
        }
        let Some(shown) = path.to_str() else {
            continue;
        };
        // A file that may not be read is no error here: it is just not searched.
        let Ok(file) = confine.open(&cx.cwd, shown, Access::Read) else {
            continue;
        };
        if file.metadata().map_or(true, |meta| meta.len() > MAX_FILE) {
            continue;
        }
        let mut reader = BufReader::with_capacity(LOOK, file);
        if reader.fill_buf().map_or(true, |first| first.contains(&0)) {
            continue;
        }
        let mut text = Vec::new();
        if reader.read_to_end(&mut text).is_err() {
            continue;
        }
        for (at, line) in String::from_utf8_lossy(&text).lines().enumerate() {
            if !pattern.is_match(line) {
                continue;
            }
            if lines.len() == MAX_MATCHES {
                lines.push(format!(
                    "[There are more than {MAX_MATCHES} lines. Use a narrower pattern or path.]"
                ));
                break 'files;
            }
            let short: String = line.chars().take(MAX_LINE).collect();
            let more = if short.len() < line.len() { "…" } else { "" };
            lines.push(format!("{shown}:{}: {short}{more}", at + 1));
        }
    }
    match lines.is_empty() {
        true => Ok("[No line fits.]".to_string()),
        false => Ok(lines.join("\n")),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Glob {
    pattern: String,
    path: Option<String>,
}

pub fn glob(confine: &Confine, args: Glob, cx: &ToolCx) -> io::Result<String> {
    let pattern = matcher(&args.pattern)?;
    let start = start(confine, cx, args.path.as_deref())?;
    let mut names = Vec::new();
    for path in files(&cx.cwd, &start) {
        let inside = path.strip_prefix(&start).unwrap_or(&path);
        let Some(shown) = path.to_str() else {
            continue;
        };
        // The same check as for a file that is read: nothing of the directories of mh.
        if !pattern.is_match(inside) || confine.locate(&cx.cwd, shown).is_err() {
            continue;
        }
        if names.len() == MAX_NAMES {
            names.push(format!(
                "[There are more than {MAX_NAMES} files. Use a narrower pattern or path.]"
            ));
            break;
        }
        names.push(shown.to_string());
    }
    match names.is_empty() {
        true => Ok("[No file fits.]".to_string()),
        false => Ok(names.join("\n")),
    }
}

#[cfg(test)]
mod tests {
    use contract_session::{AgentId, SessionId, TurnId};
    use contract_tools::{Policy, ProgressSink, ToolFilter};
    use mh_core::CancellationToken;

    use super::*;

    fn cx(cwd: &Path) -> ToolCx {
        ToolCx {
            session: SessionId::new("s"),
            agent: AgentId::new("a"),
            turn: TurnId::new("t"),
            cwd: cwd.to_path_buf(),
            allowed: ToolFilter::All,
            cancel: CancellationToken::new(),
            progress: ProgressSink::new(|_| {}),
            parent: None,
            policy: Policy::default(),
        }
    }

    /// A working directory with a directory of mh inside, and a secret next to it.
    fn tree() -> (tempfile::TempDir, PathBuf, Confine) {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let cwd = root.join("work");
        let write = |name: &str, content: &str| {
            let file = root.join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, content).unwrap();
        };
        write("work/src/lib.rs", "pub fn limit() -> u32 {\n    10\n}\n");
        write(
            "work/src/deep/tool.rs",
            "// The LIMIT is 10.\nfn tool() {}\n",
        );
        write("work/README.md", "The limit is ten.\n");
        write("work/.hidden/notes.md", "A limit that is hidden.\n");
        write("work/.gitignore", "target/\n*.log\n");
        write("work/target/out.rs", "fn limit() {}\n");
        write("work/run.log", "limit\n");
        write("work/.git/config", "limit\n");
        write("work/mh/token.md", "the limit of the secret\n");
        write("outside/secret.md", "the limit outside\n");
        std::fs::write(cwd.join("binary.rs"), b"limit\0limit").unwrap();
        std::os::unix::fs::symlink(root.join("outside"), cwd.join("link")).unwrap();
        std::os::unix::fs::symlink(root.join("outside/secret.md"), cwd.join("src/link.md"))
            .unwrap();
        let confine = Confine::new(&[cwd.join("mh")]).unwrap();
        (dir, cwd, confine)
    }

    #[test]
    fn lines_are_found_only_where_a_file_can_be_read() {
        let (_dir, cwd, confine) = tree();
        let cx = cx(&cwd);
        let find = |pattern: &str, path: Option<&str>, glob: Option<&str>, ignore_case| {
            let args = Grep {
                pattern: pattern.into(),
                path: path.map(String::from),
                glob: glob.map(String::from),
                ignore_case,
            };
            grep(&confine, args, &cx).map_err(|e| e.to_string())
        };
        // Not what git leaves out, not git itself, no binary file, nothing of mh, and
        // nothing behind a link.
        let all = find("limit", None, None, None).unwrap();
        let expected = [
            ".hidden/notes.md:1: A limit that is hidden.",
            "README.md:1: The limit is ten.",
            "src/lib.rs:1: pub fn limit() -> u32 {",
        ];
        assert_eq!(all, expected.join("\n"));
        let any_case = find("limit", Some("src"), None, Some(true)).unwrap();
        let expected = [
            "src/deep/tool.rs:1: // The LIMIT is 10.",
            "src/lib.rs:1: pub fn limit() -> u32 {",
        ];
        assert_eq!(any_case, expected.join("\n"));
        // A pattern for the names, and one file alone.
        assert_eq!(
            find("limit", None, Some("*.md"), None)
                .unwrap()
                .lines()
                .count(),
            2
        );
        let one = find(r"^\s+\d+$", Some("src/lib.rs"), None, None).unwrap();
        assert_eq!(one, "src/lib.rs:2:     10");
        assert_eq!(
            find("no such text", None, None, None).unwrap(),
            "[No line fits.]"
        );

        // The same paths are refused as for a file that is read.
        for outside in ["..", "../outside", "link", "mh", "/etc"] {
            let refused = find("limit", Some(outside), None, None);
            assert!(refused.is_err(), "{outside}: {refused:?}");
        }
        assert!(find("limit", Some("nothing"), None, None).is_err());
        assert!(find("(", None, None, None).unwrap_err().contains("regex"));
    }

    #[test]
    fn names_are_found_by_a_pattern() {
        let (_dir, cwd, confine) = tree();
        let cx = cx(&cwd);
        let find = |pattern: &str, path: Option<&str>| {
            let args = Glob {
                pattern: pattern.into(),
                path: path.map(String::from),
            };
            glob(&confine, args, &cx).map_err(|e| e.to_string())
        };
        let rust = find("**/*.rs", None).unwrap();
        assert_eq!(rust, "binary.rs\nsrc/deep/tool.rs\nsrc/lib.rs");
        // One star stays in its directory.
        assert_eq!(find("src/*.rs", None).unwrap(), "src/lib.rs");
        assert_eq!(find("*.rs", Some("src")).unwrap(), "src/lib.rs");
        // Nothing of mh, nothing that git leaves out, and no link.
        let notes = find("**/*.md", None).unwrap();
        assert_eq!(notes, ".hidden/notes.md\nREADME.md");
        assert_eq!(find("**/*.log", None).unwrap(), "[No file fits.]");
        for outside in ["..", "link", "mh"] {
            assert!(find("**/*", Some(outside)).is_err(), "{outside}");
        }
    }

    #[test]
    fn a_long_result_is_cut() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = std::fs::canonicalize(dir.path()).unwrap();
        let long = "x".repeat(MAX_LINE + 50);
        let many: String = (0..MAX_MATCHES + 5)
            .map(|n| format!("line {n} {long}\n"))
            .collect();
        std::fs::write(cwd.join("many.txt"), many).unwrap();
        let confine = Confine::new(&[]).unwrap();
        let args = Grep {
            pattern: "line".into(),
            path: None,
            glob: None,
            ignore_case: None,
        };
        let found = grep(&confine, args, &cx(&cwd)).unwrap();
        let lines: Vec<&str> = found.lines().collect();
        assert_eq!(lines.len(), MAX_MATCHES + 1);
        assert!(lines[0].ends_with('…') && lines[0].chars().count() < MAX_LINE + 30);
        assert!(lines[MAX_MATCHES].starts_with("[There are more than"));
    }
}
