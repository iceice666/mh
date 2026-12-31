//! A diff of the Service as the text of a patch. The diff element of the kit reads
//! patches, and the Service gives the lines one by one.

use std::fmt::Write as _;

use contract_workspace::{ChangeKind, FileDiff, LineKind};

/// The text that `git diff` would print for these hunks.
pub fn patch(diff: &FileDiff, kind: &ChangeKind) -> String {
    let new = diff.path.to_string_lossy();
    let old = match kind {
        ChangeKind::Renamed { from } => from.to_string_lossy(),
        _ => new.clone(),
    };
    let mut text = format!("diff --git a/{old} b/{new}\n");
    match kind {
        ChangeKind::Added => text.push_str("new file mode 100644\n"),
        ChangeKind::Deleted => text.push_str("deleted file mode 100644\n"),
        ChangeKind::Renamed { .. } => {
            let _ = writeln!(text, "rename from {old}\nrename to {new}");
        }
        ChangeKind::Modified => {}
    }
    if diff.hunks.is_empty() {
        return text;
    }
    let _ = match kind {
        ChangeKind::Added => writeln!(text, "--- /dev/null\n+++ b/{new}"),
        ChangeKind::Deleted => writeln!(text, "--- a/{old}\n+++ /dev/null"),
        _ => writeln!(text, "--- a/{old}\n+++ b/{new}"),
    };
    for hunk in &diff.hunks {
        let (a, b, c, d) = (
            hunk.old_start,
            hunk.old_lines,
            hunk.new_start,
            hunk.new_lines,
        );
        let _ = writeln!(text, "@@ -{a},{b} +{c},{d} @@");
        for line in &hunk.lines {
            let sign = match line.kind {
                LineKind::Context => ' ',
                LineKind::Added => '+',
                LineKind::Removed => '-',
            };
            let _ = writeln!(text, "{sign}{}", line.text);
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use contract_workspace::{DiffLine, Hunk};
    use gpui_component::diff::DiffFile;

    use super::*;

    fn line(kind: LineKind, old: Option<u32>, new: Option<u32>, text: &str) -> DiffLine {
        let text = text.to_string();
        DiffLine {
            kind,
            old,
            new,
            text,
        }
    }

    fn diff(path: &str) -> FileDiff {
        FileDiff {
            path: path.into(),
            hunks: vec![Hunk {
                old_start: 1,
                old_lines: 2,
                new_start: 1,
                new_lines: 3,
                lines: vec![
                    line(LineKind::Context, Some(1), Some(1), "one"),
                    line(LineKind::Removed, Some(2), None, "two"),
                    line(LineKind::Added, None, Some(2), "2"),
                    line(LineKind::Added, None, Some(3), "  3 and more"),
                ],
            }],
            summary: None,
        }
    }

    #[test]
    fn the_kit_reads_the_patch() {
        let text = patch(&diff("src/a.txt"), &ChangeKind::Modified);
        let expected = "diff --git a/src/a.txt b/src/a.txt\n--- a/src/a.txt\n+++ b/src/a.txt\n\
                        @@ -1,2 +1,3 @@\n one\n-two\n+2\n+  3 and more\n";
        assert_eq!(text, expected);
        let files = DiffFile::parse(&text).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path().as_ref(), "src/a.txt");
        assert_eq!((files[0].additions(), files[0].deletions()), (2, 1));

        // A file with another name before, and a name with a space.
        let from = "old name.txt".into();
        let text = patch(&diff("new name.txt"), &ChangeKind::Renamed { from });
        let files = DiffFile::parse(&text).unwrap();
        assert_eq!(files[0].path().as_ref(), "new name.txt");
        assert_eq!(files[0].original_path().unwrap().as_ref(), "old name.txt");
    }

    #[test]
    fn a_new_file_and_a_file_that_is_gone() {
        let mut added = diff("a.txt");
        added.hunks[0].old_start = 0;
        added.hunks[0].old_lines = 0;
        added.hunks[0].lines.retain(|l| l.kind == LineKind::Added);
        added.hunks[0].new_lines = 2;
        let files = DiffFile::parse(&patch(&added, &ChangeKind::Added)).unwrap();
        assert_eq!((files[0].additions(), files[0].deletions()), (2, 0));

        let mut gone = diff("a.txt");
        gone.hunks[0].lines = vec![
            line(LineKind::Removed, Some(1), None, "one"),
            line(LineKind::Removed, Some(2), None, "two"),
        ];
        gone.hunks[0].new_start = 0;
        gone.hunks[0].new_lines = 0;
        let files = DiffFile::parse(&patch(&gone, &ChangeKind::Deleted)).unwrap();
        assert_eq!((files[0].additions(), files[0].deletions()), (0, 2));
    }
}
