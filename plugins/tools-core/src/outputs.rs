//! Outputs that are too long for the log.

use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{self, Read as _, Seek as _, SeekFrom, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Component, Path, PathBuf};

use contract_session::SessionId;
use contract_tools::{Effect, OutputId, ToolCall, ToolCx, ToolDef, ToolOutput};
use mh_core::Context;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

pub const READ_OUTPUT: &str = "read_output";

/// The longest output that goes to the model and into the log, in bytes.
pub const LIMIT: usize = 64 * 1024;
/// What `LIMIT` leaves for the note at the end of a cut output.
const NOTE: usize = 1024;
/// The most that one call of `read_output` returns.
const PAGE: usize = LIMIT - NOTE;

#[derive(Clone)]
pub struct Outputs {
    /// Has one directory for each session.
    dir: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    id: String,
    offset: Option<u64>,
    limit: Option<usize>,
}

impl Outputs {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Cuts an output that is too long, and stores the whole of it.
    pub async fn cut(&self, mut output: ToolOutput, cx: &ToolCx) -> ToolOutput {
        let total = output.content.len();
        if total <= LIMIT {
            return output;
        }
        let end = output.content.floor_char_boundary(PAGE);
        let head = output.content[..end].to_string();
        let whole = std::mem::take(&mut output.content);
        let (outputs, session) = (self.clone(), cx.session.clone());
        let stored = tokio::task::spawn_blocking(move || outputs.store(&session, &whole)).await;
        let stored = stored.map_err(io::Error::other).and_then(|result| result);
        let note = match &stored {
            Ok(id) if cx.allowed.allows(READ_OUTPUT) => format!(
                "Read the rest with `{READ_OUTPUT}`, id \"{}\", offset {end}.",
                id.0
            ),
            Ok(_) => "The rest was left out.".to_string(),
            Err(error) => {
                tracing::warn!(%error, "cannot store a long tool output");
                "The rest could not be stored.".to_string()
            }
        };
        ToolOutput {
            content: format!("{head}\n[Cut at byte {end} of {total}. {note}]"),
            is_error: output.is_error,
            full: stored.ok(),
        }
    }

    /// Removes the stored outputs of a session. Nothing there is no error.
    pub async fn forget(&self, session: &SessionId) {
        // The id becomes a part of a path, so it must be one plain name.
        let mut parts = Path::new(session.as_str()).components();
        let is_name = matches!(
            (parts.next(), parts.next()),
            (Some(Component::Normal(_)), None)
        );
        if !is_name {
            return;
        }
        let dir = self.dir.join(session.as_str());
        let removed = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(dir)).await;
        match removed.map_err(io::Error::other).and_then(|result| result) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                tracing::warn!(%session, %error, "cannot remove the stored tool outputs");
            }
            _ => {}
        }
    }

    fn store(&self, session: &SessionId, text: &str) -> io::Result<OutputId> {
        let dir = self.dir.join(session.as_str());
        DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        let id = Uuid::new_v4().to_string();
        let mut options = OpenOptions::new();
        options.write(true).create_new(true).mode(0o600);
        options.open(dir.join(&id))?.write_all(text.as_bytes())?;
        Ok(OutputId(id))
    }

    fn read(&self, session: &SessionId, args: &ReadArgs) -> Result<String, String> {
        // The model wrote the id, so it must not become a path as it is.
        let id = Uuid::parse_str(&args.id).map_err(|_| "this is not an output id".to_string())?;
        let path = self.dir.join(session.as_str()).join(id.to_string());
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err("this session has no output with this id".to_string());
            }
            Err(e) => return Err(format!("cannot read the output: {e}")),
        };
        let offset = args.offset.unwrap_or(0);
        let limit = args.limit.unwrap_or(PAGE).clamp(4, PAGE);
        let page = (|| {
            let total = file.metadata()?.len();
            file.seek(SeekFrom::Start(offset.min(total)))?;
            let mut bytes = Vec::new();
            file.take(limit as u64).read_to_end(&mut bytes)?;
            io::Result::Ok((total, bytes))
        })();
        let (total, bytes) = page.map_err(|e| format!("cannot read the output: {e}"))?;
        if offset >= total {
            return Err(format!("the output has only {total} bytes"));
        }

        // The page can begin and end inside a character.
        let is_middle = |byte: &u8| byte & 0b1100_0000 == 0b1000_0000;
        let skipped = bytes.iter().take_while(|byte| is_middle(byte)).count();
        let bytes = &bytes[skipped..];
        let text = match std::str::from_utf8(bytes) {
            Ok(text) => text,
            Err(e) => std::str::from_utf8(&bytes[..e.valid_up_to()]).expect("checked"),
        };
        let start = offset + skipped as u64;
        let end = start + text.len() as u64;
        let more = if end < total {
            format!(" Go on with offset {end}.")
        } else {
            String::new()
        };
        Ok(format!(
            "{text}\n[Bytes {start} to {end} of {total}.{more}]"
        ))
    }

    pub fn read_tool(&self, ctx: &Context) -> ToolDef {
        let outputs = self.clone();
        ToolDef {
            name: READ_OUTPUT.to_string(),
            description: "Reads a tool output that was cut because it was too long.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "The id from the note at the cut."},
                    "offset": {"type": "integer", "minimum": 0, "description": "The first byte to read. The default is 0."},
                    "limit": {"type": "integer", "minimum": 1, "description": format!("The most bytes to read. The default and the maximum are {PAGE}.")},
                },
                "required": ["id"],
                "additionalProperties": false,
            }),
            effect: Effect::None,
            concurrent: false,
            run: ctx.callback(move |(call, cx): (ToolCall, ToolCx)| {
                let outputs = outputs.clone();
                async move {
                    let args: ReadArgs = match serde_json::from_value(call.arguments) {
                        Ok(args) => args,
                        Err(e) => return ToolOutput::error(format!("invalid arguments: {e}")),
                    };
                    let read = move || outputs.read(&cx.session, &args);
                    match tokio::task::spawn_blocking(read).await {
                        Ok(Ok(text)) => ToolOutput::ok(text),
                        Ok(Err(error)) => ToolOutput::error(error),
                        Err(error) => ToolOutput::error(error.to_string()),
                    }
                }
            }),
        }
    }
}
