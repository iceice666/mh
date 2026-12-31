use std::fs::File;
use std::io::{self, BufRead as _, BufReader, Read as _, Seek as _, SeekFrom, Write as _};
use std::sync::Arc;

use contract_tools::{Effect, ToolCall, ToolCx, ToolDef, ToolOutput};
use mh_core::Context;
use rustix::fs::{Dir, FileType};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use fs_confine::{Access, Confine, deny};

use crate::search::{glob, grep};

/// The most text that one `read_file` returns, in bytes.
const MAX_READ: usize = 1024 * 1024;
/// The largest file that `edit_file` changes, in bytes.
const MAX_EDIT: u64 = 16 * 1024 * 1024;

const PATH: &str = "The path, relative to the working directory.";

pub fn all(ctx: &Context, confine: &Arc<Confine>) -> Vec<ToolDef> {
    vec![
        tool(
            ctx,
            confine,
            "read_file",
            "Reads a text file.",
            json!({
                "path": {"type": "string", "description": PATH},
                "offset": {"type": "integer", "minimum": 1, "description": "The first line to read. The default is 1."},
                "limit": {"type": "integer", "minimum": 1, "description": "The most lines to read. The default is all."},
            }),
            &["path"],
            Effect::None,
            read_file,
        ),
        tool(
            ctx,
            confine,
            "list_dir",
            "Lists a directory. Directories end with `/`, symlinks with `@`.",
            json!({"path": {"type": "string", "description": "The path, relative to the working directory. The default is the working directory."}}),
            &[],
            Effect::None,
            list_dir,
        ),
        tool(
            ctx,
            confine,
            "grep",
            "Finds the lines that fit a regular expression, in the files below a path. \
             Each line of the result is `path:line: text`. Files that `.gitignore` leaves \
             out are not searched.",
            json!({
                "pattern": {"type": "string", "description": "A regular expression, in the syntax of the Rust crate `regex`."},
                "path": {"type": "string", "description": "A directory or a file, relative to the working directory. The default is the working directory."},
                "glob": {"type": "string", "description": "Only files whose name or path fits, like `*.rs` or `src/**/*.ts`."},
                "ignore_case": {"type": "boolean", "description": "The default is false."},
            }),
            &["pattern"],
            Effect::None,
            grep,
        ),
        tool(
            ctx,
            confine,
            "glob",
            "Finds the files whose path fits a pattern, like `**/*.rs` or `docs/*.md`. \
             `*` stays in one directory, `**` goes into all of them. Files that \
             `.gitignore` leaves out are not found.",
            json!({
                "pattern": {"type": "string"},
                "path": {"type": "string", "description": "The directory where the pattern starts, relative to the working directory. The default is the working directory."},
            }),
            &["pattern"],
            Effect::None,
            glob,
        ),
        tool(
            ctx,
            confine,
            "write_file",
            "Writes a text file. It replaces a file that is there and makes missing directories.",
            json!({
                "path": {"type": "string", "description": PATH},
                "content": {"type": "string"},
            }),
            &["path", "content"],
            Effect::Files,
            write_file,
        ),
        tool(
            ctx,
            confine,
            "edit_file",
            "Replaces a piece of text in a file. `old` must be in the file exactly once.",
            json!({
                "path": {"type": "string", "description": PATH},
                "old": {"type": "string", "description": "The text to replace, exactly as it is in the file."},
                "new": {"type": "string"},
            }),
            &["path", "old", "new"],
            Effect::Files,
            edit_file,
        ),
    ]
}

/// A tool that works on files, so it runs on a thread that may block.
#[allow(clippy::too_many_arguments)]
fn tool<A: DeserializeOwned + Send + 'static>(
    ctx: &Context,
    confine: &Arc<Confine>,
    name: &str,
    description: &str,
    properties: Value,
    required: &[&str],
    effect: Effect,
    run: fn(&Confine, A, &ToolCx) -> io::Result<String>,
) -> ToolDef {
    let confine = confine.clone();
    ToolDef {
        name: name.to_string(),
        description: description.to_string(),
        parameters: json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        }),
        effect,
        concurrent: false,
        run: ctx.callback(move |(call, cx): (ToolCall, ToolCx)| {
            let confine = confine.clone();
            async move {
                let args: A = match serde_json::from_value(call.arguments) {
                    Ok(args) => args,
                    Err(e) => return ToolOutput::error(format!("invalid arguments: {e}")),
                };
                match tokio::task::spawn_blocking(move || run(&confine, args, &cx)).await {
                    Ok(Ok(text)) => ToolOutput::ok(text),
                    Ok(Err(e)) => ToolOutput::error(e.to_string()),
                    Err(e) => ToolOutput::error(e.to_string()),
                }
            }
        }),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadFile {
    path: String,
    offset: Option<u64>,
    limit: Option<u64>,
}

fn read_file(confine: &Confine, args: ReadFile, cx: &ToolCx) -> io::Result<String> {
    let mut file = BufReader::new(confine.open(&cx.cwd, &args.path, Access::Read)?);
    if file.fill_buf()?.contains(&0) {
        return Err(io::Error::other("this is not a text file"));
    }
    let first = args.offset.unwrap_or(1).max(1);
    let too_far = |last: u64| Err(io::Error::other(format!("the file has only {last} lines")));
    for line in 1..first {
        // A long file can take a while.
        if cx.cancel.is_cancelled() {
            return Err(io::Error::other("cancelled"));
        }
        if file.skip_until(b'\n')? == 0 {
            return too_far(line - 1);
        }
    }
    let mut text = Vec::new();
    let mut line = first;
    let mut left = args.limit.unwrap_or(u64::MAX).max(1);
    let mut whole = true;
    while left > 0 {
        let room = (MAX_READ - text.len()) as u64;
        if (&mut file).take(room).read_until(b'\n', &mut text)? == 0 {
            break;
        }
        if text.len() >= MAX_READ {
            whole = false;
            break;
        }
        line += 1;
        left -= 1;
    }
    if text.is_empty() && first > 1 {
        return too_far(first - 1);
    }
    let mut text = String::from_utf8_lossy(&text).into_owned();
    if !whole && line == first {
        text.push_str(&format!(
            "\n[Line {line} is longer than {MAX_READ} bytes, and the rest of it cannot be read. \
             Go on with offset {}.]",
            line + 1
        ));
    } else if !whole {
        text.push_str(&format!(
            "\n[Stopped in line {line} after {MAX_READ} bytes. Go on with offset {line}.]"
        ));
    } else if left == 0 && !file.fill_buf()?.is_empty() {
        text.push_str(&format!("[The file goes on at line {line}.]"));
    } else if text.is_empty() {
        text.push_str("[The file is empty.]");
    }
    Ok(text)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListDir {
    path: Option<String>,
}

fn list_dir(confine: &Confine, args: ListDir, cx: &ToolCx) -> io::Result<String> {
    let dir = confine.open_dir(&cx.cwd, args.path.as_deref().unwrap_or("."))?;
    let mut names = Vec::new();
    for entry in Dir::new(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy();
        if name == "." || name == ".." {
            continue;
        }
        names.push(match entry.file_type() {
            FileType::Directory => format!("{name}/"),
            FileType::Symlink => format!("{name}@"),
            _ => name.into_owned(),
        });
    }
    if names.is_empty() {
        return Ok("[The directory is empty.]".to_string());
    }
    names.sort();
    Ok(names.join("\n"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WriteFile {
    path: String,
    content: String,
}

fn write_file(confine: &Confine, args: WriteFile, cx: &ToolCx) -> io::Result<String> {
    let mut file = confine.open(&cx.cwd, &args.path, Access::Create)?;
    replace(&mut file, &args.content)?;
    Ok(format!("Wrote {} bytes.", args.content.len()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditFile {
    path: String,
    old: String,
    new: String,
}

fn edit_file(confine: &Confine, args: EditFile, cx: &ToolCx) -> io::Result<String> {
    let mut file = confine.open(&cx.cwd, &args.path, Access::Change)?;
    if file.metadata()?.len() > MAX_EDIT {
        return Err(deny("the file is too large to edit"));
    }
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    if args.old.is_empty() {
        return Err(io::Error::other("`old` is empty"));
    }
    match text.matches(&args.old).count() {
        1 => {}
        0 => return Err(io::Error::other("`old` is not in the file")),
        n => {
            return Err(io::Error::other(format!(
                "`old` is in the file {n} times: add more of the text around it"
            )));
        }
    }
    replace(&mut file, &text.replacen(&args.old, &args.new, 1))?;
    Ok("Replaced the text.".to_string())
}

fn replace(file: &mut File, content: &str) -> io::Result<()> {
    file.seek(SeekFrom::Start(0))?;
    file.set_len(0)?;
    file.write_all(content.as_bytes())
}

#[cfg(test)]
mod tests {
    use contract_session::{AgentId, SessionId, TurnId};
    use contract_tools::{Policy, ProgressSink, ToolFilter};
    use mh_core::CancellationToken;

    use super::*;

    #[test]
    fn files_are_read_by_lines() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = std::fs::canonicalize(dir.path()).unwrap();
        let long = format!("{}\nend\n", "x".repeat(MAX_READ + 10));
        for (name, content) in [("abc", "a\nb\nc\n"), ("empty", ""), ("long", &long)] {
            std::fs::write(cwd.join(name), content).unwrap();
        }
        std::fs::write(cwd.join("binary"), [1, 0, 2]).unwrap();
        let confine = Confine::new(&[]).unwrap();
        let cx = ToolCx {
            session: SessionId::new("s"),
            agent: AgentId::new("a"),
            turn: TurnId::new("t"),
            cwd,
            allowed: ToolFilter::All,
            cancel: CancellationToken::new(),
            progress: ProgressSink::new(|_| {}),
            parent: None,
            policy: Policy::default(),
        };
        let read = |path: &str, offset, limit| {
            let args = ReadFile {
                path: path.into(),
                offset,
                limit,
            };
            read_file(&confine, args, &cx).map_err(|e| e.to_string())
        };
        assert_eq!(read("abc", None, None).unwrap(), "a\nb\nc\n");
        assert_eq!(read("abc", Some(3), Some(1)).unwrap(), "c\n");
        let part = read("abc", Some(2), Some(1)).unwrap();
        assert_eq!(part, "b\n[The file goes on at line 3.]");
        assert_eq!(read("abc", Some(2), Some(0)).unwrap(), part);
        for offset in [4, 5, 100] {
            let error = read("abc", Some(offset), None).unwrap_err();
            assert_eq!(error, "the file has only 3 lines");
        }
        assert_eq!(read("empty", None, None).unwrap(), "[The file is empty.]");
        assert!(read("binary", None, None).is_err());
        let start = read("long", None, None).unwrap();
        assert!(start.ends_with("Go on with offset 2.]"));
        assert_eq!(read("long", Some(2), None).unwrap(), "end\n");
    }
}
