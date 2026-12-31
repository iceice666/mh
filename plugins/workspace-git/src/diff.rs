//! Reads what `git diff` prints.

use std::path::{Path, PathBuf};

use contract_workspace::{
    Change, ChangeKind, DiffLine, DiffSummary, FileDiff, Hunk, LineKind, MAX_DIFF_LINES,
};

/// The options that make the output the same for every user.
pub const PLAIN: [&str; 4] = [
    "--no-color",
    "--no-ext-diff",
    "--no-textconv",
    "--find-renames",
];

/// The changes of `--name-status -z` and `--numstat -z` of the same diff.
pub fn changes(name_status: &[u8], numstat: &[u8]) -> Vec<Change> {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let mut changes = Vec::new();
    let mut fields = name_status
        .split(|byte| *byte == 0)
        .filter(|f| !f.is_empty());
    while let Some(status) = fields.next() {
        let Some(first) = fields.next() else {
            break;
        };
        let kind = match status.first() {
            Some(b'A') => ChangeKind::Added,
            Some(b'D') => ChangeKind::Deleted,
            // A rename or a copy has two paths. A copy is a new file.
            Some(b'R' | b'C') => {
                let Some(new) = fields.next() else {
                    break;
                };
                let kind = match status[0] {
                    b'R' => ChangeKind::Renamed {
                        from: PathBuf::from(text(first)),
                    },
                    _ => ChangeKind::Added,
                };
                changes.push(change(text(new), kind));
                continue;
            }
            _ => ChangeKind::Modified,
        };
        changes.push(change(text(first), kind));
    }

    // `added \t removed \t path \0`, and for a rename `added \t removed \t \0 old \0 new \0`.
    let mut fields = numstat.split(|byte| *byte == 0);
    while let Some(field) = fields.next() {
        let mut parts = field.splitn(3, |byte| *byte == b'\t');
        let (Some(added), Some(removed), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let path = match path.is_empty() {
            true => {
                fields.next();
                fields.next().map(text).unwrap_or_default()
            }
            false => text(path),
        };
        let number = |bytes: &[u8]| text(bytes).parse::<u32>().ok();
        let path = Path::new(&path);
        if let Some(change) = changes.iter_mut().find(|c| c.path == path) {
            match (number(added), number(removed)) {
                (Some(added), Some(removed)) => (change.added, change.removed) = (added, removed),
                // git writes `-` for a binary file.
                _ => change.is_binary = true,
            }
        }
    }
    changes
}

fn change(path: String, kind: ChangeKind) -> Change {
    Change {
        path: PathBuf::from(path),
        kind,
        added: 0,
        removed: 0,
        is_binary: false,
    }
}

/// The hunks of a unified diff of one file.
pub fn hunks(path: PathBuf, diff: &str) -> FileDiff {
    let mut hunks: Vec<Hunk> = Vec::new();
    let mut summary = None;
    let (mut old, mut new, mut lines) = (0, 0, 0);
    // How many lines of each side the hunk still has, by its header.
    let (mut old_left, mut new_left) = (0u32, 0u32);
    for line in diff.split('\n') {
        if let Some(header) = line.strip_prefix("@@ ") {
            let Some((old_at, new_at)) = ranges(header) else {
                continue;
            };
            (old, new) = (old_at.0, new_at.0);
            (old_left, new_left) = (old_at.1, new_at.1);
            hunks.push(Hunk {
                old_start: old_at.0,
                old_lines: old_at.1,
                new_start: new_at.0,
                new_lines: new_at.1,
                lines: Vec::new(),
            });
            continue;
        }
        let Some(hunk) = hunks.last_mut() else {
            if line.starts_with("Binary files ") || line.starts_with("GIT binary patch") {
                summary = Some(DiffSummary::Binary);
            }
            continue;
        };
        let (kind, text) = match line.as_bytes().first() {
            Some(b' ') => (LineKind::Context, &line[1..]),
            Some(b'+') => (LineKind::Added, &line[1..]),
            Some(b'-') => (LineKind::Removed, &line[1..]),
            // `\ No newline at end of file`, and the empty piece after the last line.
            _ => continue,
        };
        // Past the lines that the header counts, a line belongs to no hunk: it is the
        // header of the next file.
        if old_left == 0 && new_left == 0 {
            continue;
        }
        if kind != LineKind::Added {
            old_left = old_left.saturating_sub(1);
        }
        if kind != LineKind::Removed {
            new_left = new_left.saturating_sub(1);
        }
        let text = text.strip_suffix('\r').unwrap_or(text).to_string();
        hunk.lines.push(match kind {
            LineKind::Context => {
                (old, new) = (old + 1, new + 1);
                DiffLine {
                    kind,
                    old: Some(old - 1),
                    new: Some(new - 1),
                    text,
                }
            }
            LineKind::Added => {
                new += 1;
                DiffLine {
                    kind,
                    old: None,
                    new: Some(new - 1),
                    text,
                }
            }
            LineKind::Removed => {
                old += 1;
                DiffLine {
                    kind,
                    old: Some(old - 1),
                    new: None,
                    text,
                }
            }
        });
        lines += 1;
    }
    if lines > MAX_DIFF_LINES {
        return FileDiff {
            path,
            hunks: Vec::new(),
            summary: Some(DiffSummary::TooLarge),
        };
    }
    FileDiff {
        path,
        hunks,
        summary,
    }
}

/// `-3,7 +3,8 @@ fn name()`: the start and the length of both sides. A length that is
/// left out is 1.
fn ranges(header: &str) -> Option<((u32, u32), (u32, u32))> {
    let mut parts = header.split(' ');
    let range = |part: &str, sign: char| {
        let part = part.strip_prefix(sign)?;
        let (start, length) = match part.split_once(',') {
            Some((start, length)) => (start.parse().ok()?, length.parse().ok()?),
            None => (part.parse().ok()?, 1),
        };
        Some((start, length))
    };
    Some((range(parts.next()?, '-')?, range(parts.next()?, '+')?))
}

/// A file that git does not know yet, as a diff in which every line is new.
pub fn all_new(path: PathBuf, text: Option<&str>) -> FileDiff {
    let Some(text) = text else {
        return FileDiff {
            path,
            hunks: Vec::new(),
            summary: Some(DiffSummary::Binary),
        };
    };
    let lines: Vec<DiffLine> = text
        .lines()
        .enumerate()
        .map(|(at, line)| DiffLine {
            kind: LineKind::Added,
            old: None,
            new: Some(at as u32 + 1),
            text: line.to_string(),
        })
        .collect();
    if lines.len() > MAX_DIFF_LINES {
        return FileDiff {
            path,
            hunks: Vec::new(),
            summary: Some(DiffSummary::TooLarge),
        };
    }
    let hunk = Hunk {
        old_start: 0,
        old_lines: 0,
        new_start: 1,
        new_lines: lines.len() as u32,
        lines,
    };
    FileDiff {
        path,
        hunks: if hunk.lines.is_empty() {
            Vec::new()
        } else {
            vec![hunk]
        },
        summary: None,
    }
}

/// The text of a file with one hunk taken back: where the new lines of the hunk are,
/// the old ones are again. `None` when the new lines are not there, or in more than
/// one place.
pub fn without(text: &str, hunk: &Hunk) -> Option<String> {
    let side = |not: LineKind| -> Vec<&str> {
        let lines = hunk.lines.iter().filter(|line| line.kind != not);
        lines.map(|line| line.text.as_str()).collect()
    };
    let (new, old) = (side(LineKind::Removed), side(LineKind::Added));
    let ending = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let bare = |line: &str| line.trim_end_matches(['\n', '\r']).to_string();
    let fits = |at: usize| {
        at + new.len() <= lines.len() && (0..new.len()).all(|i| bare(lines[at + i]) == new[i])
    };
    // Where git said, or else the one place where the lines are now.
    let said = match hunk.new_lines {
        // A hunk that only removed lines names the line before them.
        0 => hunk.new_start as usize,
        _ => (hunk.new_start as usize).saturating_sub(1),
    };
    let at = match fits(said) {
        true => said,
        false if new.is_empty() => return None,
        false => {
            let mut places = (0..=lines.len().saturating_sub(new.len())).filter(|at| fits(*at));
            let first = places.next()?;
            if places.next().is_some() {
                return None;
            }
            first
        }
    };
    let ends_with_line = text.is_empty() || text.ends_with('\n');
    let mut out = String::with_capacity(text.len());
    out.extend(lines[..at].iter().copied());
    // The last line before can be without an end.
    if at > 0 && !lines[at - 1].ends_with('\n') && !old.is_empty() {
        out.push_str(ending);
    }
    for line in &old {
        out.push_str(line);
        out.push_str(ending);
    }
    out.extend(lines[at + new.len()..].iter().copied());
    // A file without an end of its last line stays one.
    if !ends_with_line && out.ends_with('\n') && at + new.len() >= lines.len() {
        out.truncate(out.trim_end_matches(['\n', '\r']).len());
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIFF: &str = "diff --git a/src/a.rs b/src/a.rs
index 1111111..2222222 100644
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,4 +1,5 @@ fn main() {
 one
-two
+2
+2.5
 three
 four
@@ -10 +11,0 @@
-ten
\\ No newline at end of file
";

    #[test]
    fn a_diff_becomes_hunks_with_line_numbers() {
        let diff = hunks("src/a.rs".into(), DIFF);
        assert_eq!(diff.summary, None);
        assert_eq!(diff.hunks.len(), 2);
        let first = &diff.hunks[0];
        assert_eq!((first.old_start, first.old_lines), (1, 4));
        assert_eq!((first.new_start, first.new_lines), (1, 5));
        let numbers: Vec<_> = first.lines.iter().map(|l| (l.old, l.new)).collect();
        let expected = [
            (Some(1), Some(1)),
            (Some(2), None),
            (None, Some(2)),
            (None, Some(3)),
            (Some(3), Some(4)),
            (Some(4), Some(5)),
        ];
        assert_eq!(numbers, expected);
        assert_eq!(first.lines[2].text, "2");
        let second = &diff.hunks[1];
        assert_eq!((second.old_start, second.old_lines), (10, 1));
        assert_eq!((second.new_start, second.new_lines), (11, 0));
        assert_eq!(second.lines.len(), 1);

        let binary = hunks(
            "a.png".into(),
            "diff --git a/a.png b/a.png\nBinary files a/a.png and b/a.png differ\n",
        );
        assert_eq!(binary.summary, Some(DiffSummary::Binary));
        let long: String = (0..MAX_DIFF_LINES + 1).map(|n| format!("+{n}\n")).collect();
        let header = format!("@@ -0,0 +1,{} @@\n", MAX_DIFF_LINES + 1);
        let large = hunks("big".into(), &(header + &long));
        assert_eq!(large.summary, Some(DiffSummary::TooLarge));
        assert!(large.hunks.is_empty());
    }

    #[test]
    fn the_lists_of_git_become_changes() {
        let status =
            b"M\0src/a.rs\0A\0new file.txt\0D\0gone.rs\0R087\0old.rs\0renamed.rs\0M\0pic.png\0";
        let numstat = b"2\t1\tsrc/a.rs\x003\t0\tnew file.txt\x000\t9\tgone.rs\x001\t1\t\0old.rs\0renamed.rs\0-\t-\tpic.png\0";
        let all = changes(status, numstat);
        let short: Vec<_> = all
            .iter()
            .map(|c| (c.path.to_str().unwrap(), c.added, c.removed, c.is_binary))
            .collect();
        let expected = [
            ("src/a.rs", 2, 1, false),
            ("new file.txt", 3, 0, false),
            ("gone.rs", 0, 9, false),
            ("renamed.rs", 1, 1, false),
            ("pic.png", 0, 0, true),
        ];
        assert_eq!(short, expected);
        assert_eq!(all[1].kind, ChangeKind::Added);
        assert_eq!(all[2].kind, ChangeKind::Deleted);
        let renamed = ChangeKind::Renamed {
            from: "old.rs".into(),
        };
        assert_eq!(all[3].kind, renamed);
    }

    #[test]
    fn a_hunk_is_taken_back() {
        let diff = hunks("a".into(), DIFF);
        let now = "one\n2\n2.5\nthree\nfour\nfive\n";
        let before = without(now, &diff.hunks[0]).unwrap();
        assert_eq!(before, "one\ntwo\nthree\nfour\nfive\n");
        // The lines moved down since the diff was made.
        let moved = format!("zero\n{now}");
        assert_eq!(
            without(&moved, &diff.hunks[0]).unwrap(),
            "zero\none\ntwo\nthree\nfour\nfive\n"
        );
        // They are not there any more, or twice.
        assert_eq!(without("one\n2\nthree\n", &diff.hunks[0]), None);
        assert_eq!(without(&format!("x\n{now}{now}"), &diff.hunks[0]), None);
        // The ends of the lines stay as they are in the file.
        let crlf = now.replace('\n', "\r\n");
        let before = without(&crlf, &diff.hunks[0]).unwrap();
        assert_eq!(before, "one\r\ntwo\r\nthree\r\nfour\r\nfive\r\n");

        // Lines that were only removed come back after the line that git names.
        let nine: String = (1..=9).map(|n| format!("{n}\n")).collect();
        let back = without(&format!("{nine}x\ny\n"), &diff.hunks[1]);
        assert_eq!(back.unwrap(), format!("{nine}x\ny\nten\n"));
        let all = all_new("n".into(), Some("a\nb\n"));
        assert_eq!(without("a\nb\n", &all.hunks[0]).unwrap(), "");
        assert_eq!(all_new("n".into(), None).summary, Some(DiffSummary::Binary));
    }
}
