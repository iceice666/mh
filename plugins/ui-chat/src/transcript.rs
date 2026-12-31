//! What a conversation looks like, made from the events of its session.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use contract_agent::{
    Answer, ApprovalId, Effort, Image, LiveEvent, Mode, ModelId, Question, QuestionId, QueueKind,
    QueuedId, Reply, RequestKey, Rule, Seq, SessionEvent, SessionId, SessionItem,
    SubsessionOutcome, Timestamp, ToolCallId, TurnId, TurnOutcome, UnqueueReason, Usage,
};
use contract_llm::Block;
use serde_json::Value;

/// The most of one output that is shown, in bytes.
const MAX_OUTPUT: usize = 20_000;

/// The tools that only look. Calls of them that follow each other become one row.
const READ_ONLY: [&str; 5] = ["read_file", "list_dir", "read_output", "grep", "glob"];

/// The longest files that are compared line by line, in lines. Longer ones only count
/// their lines.
const MAX_DIFF_LINES: usize = 2000;

#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    User(String),
    /// The pictures of the message before it.
    Pictures(Vec<Picture>),
    /// Something that the agent wants to know from the user.
    Asked {
        question: QuestionId,
        ask: Question,
        /// `None` while it waits for the user.
        reply: Option<Reply>,
    },
    /// What the model thought before a reply, in the form that a person can read.
    Thought {
        text: String,
        /// How long the reply took. `None` while it comes.
        seconds: Option<u64>,
    },
    /// Markdown of the model.
    Assistant(String),
    Tool(Tool),
    /// Calls that only look, one after another.
    Reads(Vec<Tool>),
    Child {
        session: SessionId,
        agent: String,
        /// `None` while it runs.
        outcome: Option<String>,
    },
    /// A model call failed and starts again.
    Retry {
        error: String,
        wait_ms: u64,
    },
    /// The model or the effort of the session changed.
    Divider(String),
    /// The end of a turn.
    Footer(Footer),
    /// A row that is not needed any more. It takes no room.
    Gone,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Footer {
    /// The place of the end of the turn in the log. A copy of the session can start
    /// there.
    pub seq: Seq,
    /// The files can go back to how they were before this turn.
    pub turn: TurnId,
    pub seconds: u64,
    pub usage: Usage,
    /// Why the turn did not complete. `None` for one that did.
    pub problem: Option<String>,
    pub is_error: bool,
    /// The last text of the model in the turn, for the clipboard.
    pub reply: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tool {
    pub name: String,
    /// The arguments as a text, for the tools that have no picture of their own and for
    /// every call that waits for an answer.
    pub arguments: String,
    /// The arguments. `Null` when the model wrote something that is not JSON.
    pub input: Value,
    /// The progress, and then the result.
    pub output: String,
    pub state: ToolState,
    /// How long the call took.
    pub seconds: Option<u64>,
    started: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ToolState {
    Running,
    /// The user has to decide.
    Asking {
        approval: ApprovalId,
        /// The rules that the answer can keep.
        offers: Vec<Rule>,
        /// The tool that made this call, when the model did not.
        from: Option<String>,
    },
    Done,
    Failed,
}

/// How a tool is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Read,
    Edit,
    Shell,
    Script,
    Other,
}

/// An input that waits for the turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiting {
    pub id: QueuedId,
    /// The key of the request that put it there. The window knows its own by it.
    pub key: RequestKey,
    pub text: String,
    pub images: Vec<Image>,
    pub how: QueueKind,
}

/// An input that left the queue without a turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Returned {
    pub key: RequestKey,
    pub text: String,
    pub images: Vec<Image>,
    pub reason: UnqueueReason,
}

/// A picture of the user, ready to draw. It is decoded one time.
#[derive(Clone)]
pub struct Picture(pub Arc<gpui::Image>);

impl Picture {
    /// `None` for bytes that are not base64, or a kind that the window cannot draw.
    pub fn new(image: &Image) -> Option<Self> {
        use base64::Engine as _;
        let format = match image.media_type.as_str() {
            "image/png" => gpui::ImageFormat::Png,
            "image/jpeg" => gpui::ImageFormat::Jpeg,
            "image/gif" => gpui::ImageFormat::Gif,
            "image/webp" => gpui::ImageFormat::Webp,
            _ => return None,
        };
        let bytes = base64::engine::general_purpose::STANDARD.decode(&image.data);
        Some(Self(Arc::new(gpui::Image::from_bytes(format, bytes.ok()?))))
    }
}

impl PartialEq for Picture {
    fn eq(&self, other: &Self) -> bool {
        self.0.id() == other.0.id()
    }
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Picture({} bytes)", self.0.bytes.len())
    }
}

/// Which entries have to be drawn again.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// There is a new entry at the end.
    New,
    Changed(usize),
    /// All entries are gone.
    Cleared,
}

/// The reply in progress.
struct Live {
    turn: TurnId,
    /// Counts the replies of the turn and the attempts.
    place: (u32, u32),
    text: String,
    /// The entry with the text. There is none before the first text.
    entry: Option<usize>,
    thought: String,
    thought_entry: Option<usize>,
}

/// Where the entry of a call is: the entry, and the place in it for a row of several.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Place {
    entry: usize,
    part: usize,
}

#[derive(Default)]
pub struct Transcript {
    entries: Vec<Entry>,
    /// The number of the event that is taken in now.
    seq: Seq,
    /// The numbers of the messages of the user and of the model, each with the entry
    /// that shows its text.
    messages: Vec<(Seq, usize)>,
    live: Option<Live>,
    /// The entries of the calls and requests that have no end yet.
    calls: HashMap<ToolCallId, Place>,
    /// The names of the calls of the running turn.
    names: HashMap<ToolCallId, String>,
    approvals: HashMap<ApprovalId, Place>,
    children: HashMap<SessionId, usize>,
    /// The row that says that a model call starts again.
    retry: Option<usize>,
    /// The turn that runs.
    pub turn: Option<TurnId>,
    turn_started: Option<Timestamp>,
    /// The time of the last event of the turn. A reply took the time since then.
    last_at: Option<Timestamp>,
    /// The last text of the model in the turn.
    last_text: String,
    /// The model that the session names.
    pub model: Option<ModelId>,
    pub effort: Option<Effort>,
    pub mode: Mode,
    /// The working directory. `None` until the first event is there.
    pub cwd: Option<PathBuf>,
    /// All events up to now were delivered.
    pub is_complete: bool,
    /// The inputs that wait, the oldest first.
    pub queue: Vec<Waiting>,
    /// The inputs that left the queue without a turn, since the last look. The view
    /// takes them out.
    pub returned: Vec<Returned>,
    /// What the user sent in this session, the oldest first.
    pub sent: Vec<String>,
    /// How many tokens the last model call had in all.
    pub context: u64,
}

/// The model and the files that it reads write this text. Some characters are invisible
/// or change the order of the others, so a command could look like another one.
pub fn readable(text: &str) -> String {
    let reorders = |c: &char| matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let is_shown = |c: &char| !(c.is_control() || reorders(c)) || matches!(c, '\n' | '\t');
    text.chars().filter(is_shown).collect()
}

/// The start of a long output.
fn cut(text: &str) -> String {
    let end = text.floor_char_boundary(MAX_OUTPUT);
    let mut shown = readable(&text[..end]);
    if end < text.len() {
        shown.push_str(&format!("\n… and {} more bytes", text.len() - end));
    }
    shown
}

fn outcome(outcome: TurnOutcome) -> String {
    match outcome {
        TurnOutcome::Completed => "completed".to_string(),
        TurnOutcome::Cancelled { reason } => format!("cancelled: {reason}"),
        TurnOutcome::Failed { reason } => format!("failed: {reason}"),
    }
}

fn seconds_between(from: Option<Timestamp>, to: Timestamp) -> u64 {
    from.map_or(0, |from| to.0.saturating_sub(from.0) / 1000)
}

/// A time for a row, like `8s` or `2m 05s`.
pub fn duration(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h {:02}m", seconds / 3600, seconds % 3600 / 60),
    }
}

/// A number of tokens, like `950` or `12.3k`.
pub fn tokens(count: u64) -> String {
    match count {
        0..1000 => count.to_string(),
        1000..1_000_000 => format!("{:.1}k", count as f64 / 1000.0),
        _ => format!("{:.2}M", count as f64 / 1_000_000.0),
    }
}

/// How many lines a change adds and removes. The lines that both texts have, in the
/// same order, are no change.
pub fn changed_lines(old: &str, new: &str) -> (usize, usize) {
    let (old, new): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    if old.len() > MAX_DIFF_LINES || new.len() > MAX_DIFF_LINES {
        return (new.len(), old.len());
    }
    // The longest common subsequence, one row at a time.
    let mut row = vec![0usize; new.len() + 1];
    for a in &old {
        let mut before = 0;
        for (j, b) in new.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = match a == b {
                true => before + 1,
                false => above.max(row[j]),
            };
            before = above;
        }
    }
    let same = row[new.len()];
    (new.len() - same, old.len() - same)
}

/// What a line of a change is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sign {
    Same,
    Added,
    Removed,
}

/// The most cells of the table that compares two texts. Larger changes are shown as
/// everything removed and everything added.
const MAX_DIFF_CELLS: usize = 400_000;

/// The lines of both texts in one list: what stays, what goes and what comes.
pub fn diff_lines(old: &str, new: &str) -> Vec<(Sign, String)> {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let line = |sign, text: &&str| (sign, text.to_string());
    if a.len().saturating_mul(b.len()) > MAX_DIFF_CELLS {
        let removed = a.iter().map(|text| line(Sign::Removed, text));
        return removed
            .chain(b.iter().map(|text| line(Sign::Added, text)))
            .collect();
    }
    // `common[i][j]` is the length of the longest common subsequence of what follows.
    let width = b.len() + 1;
    let mut common = vec![0u32; (a.len() + 1) * width];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            common[i * width + j] = match a[i] == b[j] {
                true => common[(i + 1) * width + j + 1] + 1,
                false => common[(i + 1) * width + j].max(common[i * width + j + 1]),
            };
        }
    }
    let mut lines = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            lines.push(line(Sign::Same, &a[i]));
            (i, j) = (i + 1, j + 1);
        } else if common[(i + 1) * width + j] >= common[i * width + j + 1] {
            lines.push(line(Sign::Removed, &a[i]));
            i += 1;
        } else {
            lines.push(line(Sign::Added, &b[j]));
            j += 1;
        }
    }
    lines.extend(a[i..].iter().map(|text| line(Sign::Removed, text)));
    lines.extend(b[j..].iter().map(|text| line(Sign::Added, text)));
    lines
}

impl Tool {
    fn new(name: String, arguments: &str, at: Option<Timestamp>) -> Self {
        let input: Value = serde_json::from_str(arguments).unwrap_or_default();
        // Some models write nothing for a tool without arguments.
        let shown = match &input {
            Value::Null => readable(arguments),
            input => readable(&serde_json::to_string_pretty(input).unwrap_or_default()),
        };
        Self {
            name,
            arguments: shown,
            input,
            output: String::new(),
            state: ToolState::Running,
            seconds: None,
            started: at,
        }
    }

    pub fn kind(&self) -> Kind {
        match self.name.as_str() {
            "write_file" | "edit_file" => Kind::Edit,
            "shell" => Kind::Shell,
            "run_script" => Kind::Script,
            name if READ_ONLY.contains(&name) => Kind::Read,
            _ => Kind::Other,
        }
    }

    fn text(&self, key: &str) -> Option<String> {
        self.input.get(key)?.as_str().map(readable)
    }

    /// The text before and after a change of a file. A new file has nothing before.
    pub fn change(&self) -> Option<(String, String)> {
        match self.name.as_str() {
            "edit_file" => Some((self.text("old")?, self.text("new")?)),
            "write_file" => Some((String::new(), self.text("content")?)),
            _ => None,
        }
    }

    /// The arguments on one line. The element cuts the end, but the text is measured
    /// before.
    fn arguments_line(&self) -> String {
        let words: Vec<&str> = self.arguments.split_whitespace().collect();
        words.join(" ").chars().take(300).collect()
    }

    /// What the row says before it is opened.
    pub fn headline(&self) -> String {
        let path = || self.text("path").unwrap_or_else(|| ".".to_string());
        match (self.kind(), self.name.as_str()) {
            (Kind::Read, "read_file") => format!("Read {}", path()),
            (Kind::Read, "list_dir") => format!("Listed {}", path()),
            (Kind::Read, "read_output") => "Read more of an output".to_string(),
            (Kind::Read, "grep") => {
                let pattern = self.text("pattern").unwrap_or_default();
                format!("Searched for {pattern} in {}", path())
            }
            (Kind::Read, "glob") => {
                let pattern = self.text("pattern").unwrap_or_default();
                format!("Looked for files like {pattern}")
            }
            (Kind::Edit, name) => {
                let verb = if name == "write_file" {
                    "Wrote"
                } else {
                    "Edited"
                };
                let counts = self.change().map(|(old, new)| changed_lines(&old, &new));
                match counts {
                    Some((added, removed)) => format!("{verb} {} +{added} -{removed}", path()),
                    None => format!("{verb} {}", path()),
                }
            }
            (Kind::Shell, _) => {
                let command = self.text("command").unwrap_or_default();
                let first = command.lines().next().unwrap_or_default();
                first.chars().take(300).collect()
            }
            (Kind::Script, _) => "Ran a script".to_string(),
            _ => format!("{} {}", self.name, self.arguments_line())
                .trim()
                .to_string(),
        }
    }

    /// The last lines of the output, for a command that still runs.
    pub fn tail(&self, lines: usize) -> String {
        let all: Vec<&str> = self.output.lines().collect();
        all[all.len().saturating_sub(lines)..].join("\n")
    }

    pub fn state_text(&self) -> &'static str {
        match self.state {
            ToolState::Running => "running",
            ToolState::Asking { .. } => "waits for you",
            ToolState::Done => "done",
            ToolState::Failed => "failed",
        }
    }
}

/// What a row of several calls says before it is opened.
pub fn reads_headline(tools: &[Tool]) -> String {
    let all = |name: &str| tools.iter().all(|tool| tool.name == name);
    match tools {
        [one] => one.headline(),
        _ if all("read_file") => format!("Read {} files", tools.len()),
        _ if all("list_dir") => format!("Listed {} directories", tools.len()),
        _ if all("grep") => format!("Searched {} times", tools.len()),
        _ => format!("Looked {} times", tools.len()),
    }
}

impl Transcript {
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The entry with the text of the message that the event `seq` is.
    pub fn message(&self, seq: Seq) -> Option<usize> {
        let found = self.messages.iter().find(|(of, _)| *of == seq);
        found.map(|(_, entry)| *entry)
    }

    pub fn apply(&mut self, item: SessionItem) -> Vec<Change> {
        let mut changes = Vec::new();
        match item {
            SessionItem::Durable { seq, at, event } => {
                self.seq = seq;
                let is_message = matches!(
                    event,
                    SessionEvent::UserMessage { .. } | SessionEvent::AssistantMessage { .. }
                );
                let mut next = self.entries.len();
                self.event(at, event, &mut changes);
                if is_message {
                    // The text of a reply can be in an entry that was there before.
                    let mut touched = changes.iter().filter_map(|change| match change {
                        Change::New => {
                            next += 1;
                            Some(next - 1)
                        }
                        Change::Changed(at) => Some(*at),
                        Change::Cleared => None,
                    });
                    let has_text = |at: &usize| {
                        let entry = self.entries.get(*at);
                        matches!(entry, Some(Entry::User(_) | Entry::Assistant(_)))
                    };
                    if let Some(at) = touched.find(has_text) {
                        self.messages.push((seq, at));
                    }
                }
            }
            SessionItem::Live(LiveEvent::AssistantDelta {
                turn,
                reply,
                attempt,
                offset,
                text,
            }) => self.delta(turn, (reply, attempt), offset, &text, &mut changes),
            SessionItem::Live(LiveEvent::ReasoningDelta {
                turn,
                reply,
                attempt,
                text,
                ..
            }) => self.thinks(turn, (reply, attempt), &text, &mut changes),
            SessionItem::Live(LiveEvent::Retrying {
                turn,
                reply,
                attempt,
                error,
                wait_ms,
            }) => {
                // The text and the thoughts of the attempt before are not a part of
                // the reply.
                self.start_live(turn, (reply, attempt), &mut changes);
                let retry = Entry::Retry {
                    error: readable(&error),
                    wait_ms,
                };
                match self.retry {
                    Some(at) => self.set(at, retry, &mut changes),
                    None => self.retry = Some(self.push(retry, &mut changes)),
                }
            }
            SessionItem::Live(LiveEvent::ToolProgress { call, text, .. }) => {
                if let Some(&place) = self.calls.get(&call)
                    && let Some(tool) = self.tool_mut(place)
                    && tool.output.len() < MAX_OUTPUT
                {
                    tool.output.push_str(&readable(&text));
                    changes.push(Change::Changed(place.entry));
                }
            }
            SessionItem::Snapshot(reply) => {
                self.is_complete = true;
                if let Some(reply) = reply {
                    let place = (reply.reply, reply.attempt);
                    // It has everything, also what was lost.
                    self.start_live(reply.turn.clone(), place, &mut changes);
                    self.delta(reply.turn, place, 0, &reply.text, &mut changes);
                }
            }
            SessionItem::Reset => {
                *self = Self::default();
                changes.push(Change::Cleared);
            }
        }
        changes
    }

    fn push(&mut self, entry: Entry, changes: &mut Vec<Change>) -> usize {
        self.entries.push(entry);
        changes.push(Change::New);
        self.entries.len() - 1
    }

    fn set(&mut self, at: usize, entry: Entry, changes: &mut Vec<Change>) {
        self.entries[at] = entry;
        changes.push(Change::Changed(at));
    }

    fn tool_mut(&mut self, place: Place) -> Option<&mut Tool> {
        match self.entries.get_mut(place.entry)? {
            Entry::Tool(tool) => Some(tool),
            Entry::Reads(tools) => tools.get_mut(place.part),
            _ => None,
        }
    }

    /// Makes `live` the reply at `place`. Another attempt at the same reply keeps the
    /// entries, but not what is in them.
    fn start_live(&mut self, turn: TurnId, place: (u32, u32), changes: &mut Vec<Change>) {
        let old = self.live.take();
        let kept = old.filter(|live| live.turn == turn && live.place.0 == place.0);
        let (entry, thought_entry) = kept.map_or((None, None), |l| (l.entry, l.thought_entry));
        if let Some(at) = entry {
            self.set(at, Entry::Assistant(String::new()), changes);
        }
        if let Some(at) = thought_entry {
            let empty = Entry::Thought {
                text: String::new(),
                seconds: None,
            };
            self.set(at, empty, changes);
        }
        self.live = Some(Live {
            turn,
            place,
            text: String::new(),
            entry,
            thought: String::new(),
            thought_entry,
        });
    }

    /// Whether something live belongs to the reply in progress, which this makes the
    /// reply at `place` if it is a newer one.
    fn is_live(&mut self, turn: &TurnId, place: (u32, u32), changes: &mut Vec<Change>) -> bool {
        match &self.live {
            Some(live) if live.turn == *turn && live.place == place => {}
            Some(live) if live.turn == *turn && live.place > place => return false,
            _ => self.start_live(turn.clone(), place, changes),
        }
        true
    }

    /// Text of the reply at `place`, which starts at `offset` in it.
    fn delta(
        &mut self,
        turn: TurnId,
        place: (u32, u32),
        offset: u64,
        text: &str,
        changes: &mut Vec<Change>,
    ) {
        if !self.is_live(&turn, place, changes) {
            return;
        }
        let live = self.live.as_mut().expect("it was set above");
        // After a gap there is a snapshot, which starts at 0 again.
        let known = live.text.len().checked_sub(offset as usize);
        let Some(new) = known.and_then(|known| text.get(known..)) else {
            return;
        };
        live.text.push_str(new);
        let text = live.text.clone();
        match live.entry {
            Some(at) => self.set(at, Entry::Assistant(text), changes),
            None if text.is_empty() => {}
            None => {
                let at = self.push(Entry::Assistant(text), changes);
                self.live.as_mut().expect("it was set above").entry = Some(at);
            }
        }
    }

    /// A part of the thoughts of the reply at `place`. A window that comes late shows
    /// them from where they are, because nothing gives it the start.
    fn thinks(&mut self, turn: TurnId, place: (u32, u32), text: &str, changes: &mut Vec<Change>) {
        if !self.is_live(&turn, place, changes) {
            return;
        }
        let live = self.live.as_mut().expect("it was set above");
        live.thought.push_str(&readable(text));
        let thought = Entry::Thought {
            text: live.thought.clone(),
            seconds: None,
        };
        match live.thought_entry {
            Some(at) => self.set(at, thought, changes),
            // The text has its entry already: the thoughts came after it.
            None if live.entry.is_some() => {}
            None => {
                let at = self.push(thought, changes);
                self.live.as_mut().expect("it was set above").thought_entry = Some(at);
            }
        }
    }

    fn event(&mut self, at: Timestamp, event: SessionEvent, changes: &mut Vec<Change>) {
        match event {
            SessionEvent::SessionCreated {
                model,
                cwd,
                effort,
                mode,
                ..
            } => {
                (self.model, self.effort, self.mode) = (model, effort, mode);
                self.cwd = Some(cwd);
            }
            SessionEvent::ModelChanged { model, effort } => {
                // Before the first message it is no change of anything.
                if !self.entries.is_empty() {
                    let name = model.as_ref().map(ModelId::to_string);
                    let mut line = name.unwrap_or_else(|| "the default model".to_string());
                    if let Some(effort) = &effort {
                        line.push_str(&format!(", effort {effort}"));
                    }
                    self.push(Entry::Divider(format!("Now with {line}")), changes);
                }
                (self.model, self.effort) = (model, effort);
            }
            SessionEvent::ModeChanged { mode } => self.mode = mode,
            SessionEvent::SessionRenamed { .. } | SessionEvent::SessionArchived { .. } => {}
            SessionEvent::InputQueued {
                queued,
                input,
                key,
                how,
            } => self.queue.push(Waiting {
                id: queued,
                key,
                text: input.text,
                images: input.images,
                how,
            }),
            SessionEvent::InputUnqueued { queued, reason } => {
                if let Some(waiting) = self.unqueue(&queued) {
                    self.returned.push(Returned {
                        key: waiting.key,
                        text: waiting.text,
                        images: waiting.images,
                        reason,
                    });
                }
            }
            SessionEvent::UserMessage { input, queued } => {
                if let Some(queued) = queued {
                    self.unqueue(&queued);
                }
                self.sent.push(input.text.clone());
                self.push(Entry::User(readable(&input.text)), changes);
                let pictures: Vec<_> = input.images.iter().filter_map(Picture::new).collect();
                if !pictures.is_empty() {
                    self.push(Entry::Pictures(pictures), changes);
                }
                self.last_at = Some(at);
            }
            SessionEvent::TurnStarted { turn, .. } => {
                self.turn = Some(turn);
                self.turn_started = Some(at);
                self.last_at = Some(at);
                self.last_text.clear();
                self.names.clear();
            }
            SessionEvent::AssistantMessage {
                turn,
                reply,
                content,
                usage,
                ..
            } => {
                // The provider said nothing about a reply that was interrupted.
                if usage.input > 0 {
                    self.context = usage.input + usage.output;
                }
                self.reply(at, turn, reply, content, changes);
                self.last_at = Some(at);
            }
            SessionEvent::ApprovalRequested {
                approval,
                call,
                parent,
                offers,
                ..
            } => {
                let from = parent.and_then(|parent| self.names.get(&parent).cloned());
                let asking = ToolState::Asking {
                    approval: approval.clone(),
                    offers,
                    from,
                };
                // The whole call: with a hook, it can be another one than the model made.
                let arguments = serde_json::to_string(&call.arguments).unwrap_or_default();
                let mut asked = Tool::new(readable(&call.name), &arguments, Some(at));
                asked.state = asking;
                // A call that another tool made has no entry, and one of several in a
                // row gets its own, so that the user sees all of it.
                let place = self.calls.get(&call.id).copied();
                let is_alone = |place: &Place| matches!(self.entries[place.entry], Entry::Tool(_));
                let place = match place.filter(is_alone) {
                    Some(place) => {
                        if let Some(tool) = self.tool_mut(place) {
                            asked.started = tool.started;
                            *tool = asked;
                        }
                        changes.push(Change::Changed(place.entry));
                        place
                    }
                    None => {
                        let entry = self.push(Entry::Tool(asked), changes);
                        Place { entry, part: 0 }
                    }
                };
                self.approvals.insert(approval, place);
            }
            SessionEvent::QuestionAsked { question, ask, .. } => {
                let entry = Entry::Asked {
                    question,
                    ask,
                    reply: None,
                };
                self.push(entry, changes);
            }
            SessionEvent::QuestionAnswered { question, reply } => {
                let is_it = |entry: &Entry| matches!(entry, Entry::Asked { question: asked, .. } if *asked == question);
                // The question is near the end: look from there.
                if let Some(at) = self.entries.iter().rposition(is_it) {
                    if let Entry::Asked { reply: slot, .. } = &mut self.entries[at] {
                        *slot = Some(reply);
                    }
                    changes.push(Change::Changed(at));
                }
            }
            SessionEvent::ApprovalResolved { approval, answer } => {
                if let Some(place) = self.approvals.remove(&approval) {
                    let is_running = self.calls.values().any(|other| *other == place);
                    if let Some(tool) = self.tool_mut(place) {
                        tool.state = match &answer {
                            Answer::Reject { .. } => ToolState::Failed,
                            Answer::Approve { .. } if is_running => ToolState::Running,
                            // There will be no result for the call of another tool.
                            Answer::Approve { .. } => ToolState::Done,
                        };
                        if let Answer::Reject { note } = &answer {
                            tool.output = match note.as_deref().map(str::trim) {
                                Some(note) if !note.is_empty() => {
                                    format!("rejected: {}", readable(note))
                                }
                                _ => "rejected".to_string(),
                            };
                        }
                    }
                    changes.push(Change::Changed(place.entry));
                }
            }
            SessionEvent::ToolResult { call, output, .. } => {
                if let Some(place) = self.calls.remove(&call)
                    && let Some(tool) = self.tool_mut(place)
                {
                    tool.output = cut(&output.content);
                    tool.seconds = Some(seconds_between(tool.started, at));
                    tool.state = match output.is_error {
                        true => ToolState::Failed,
                        false => ToolState::Done,
                    };
                    changes.push(Change::Changed(place.entry));
                }
                self.last_at = Some(at);
            }
            SessionEvent::ChildSessionStarted { session, agent, .. } => {
                let entry = Entry::Child {
                    session: session.clone(),
                    agent: readable(agent.as_str()),
                    outcome: None,
                };
                let at = self.push(entry, changes);
                self.children.insert(session, at);
            }
            SessionEvent::ChildSessionEnded {
                session,
                outcome: ended,
            } => {
                if let Some(at) = self.children.remove(&session)
                    && let Entry::Child { outcome: shown, .. } = &mut self.entries[at]
                {
                    *shown = Some(match ended {
                        SubsessionOutcome::Unused => "not used".to_string(),
                        SubsessionOutcome::Turn(turn) => readable(&outcome(turn)),
                    });
                    changes.push(Change::Changed(at));
                }
            }
            SessionEvent::TurnEnded {
                turn,
                outcome: ended,
                usage,
            } => {
                self.turn = None;
                self.live = None;
                if let Some(retry) = self.retry.take() {
                    self.set(retry, Entry::Gone, changes);
                }
                let (problem, is_error) = match ended {
                    TurnOutcome::Completed => (None, false),
                    TurnOutcome::Cancelled { reason } => {
                        (Some(readable(&format!("Cancelled: {reason}"))), false)
                    }
                    TurnOutcome::Failed { reason } => {
                        (Some(readable(&format!("Failed: {reason}"))), true)
                    }
                };
                let footer = Footer {
                    seq: self.seq,
                    turn,
                    seconds: seconds_between(self.turn_started.take(), at),
                    usage,
                    problem,
                    is_error,
                    reply: std::mem::take(&mut self.last_text),
                };
                self.push(Entry::Footer(footer), changes);
                self.last_at = None;
            }
            SessionEvent::Compacted { summary, .. } => {
                // An empty one is of an older version, which did nothing with it.
                if !summary.is_empty() {
                    let text = "The model goes on from a summary of what is above";
                    self.push(Entry::Divider(text.to_string()), changes);
                }
            }
        }
    }

    fn unqueue(&mut self, queued: &QueuedId) -> Option<Waiting> {
        let at = self
            .queue
            .iter()
            .position(|waiting| waiting.id == *queued)?;
        Some(self.queue.remove(at))
    }

    /// A whole reply. Its text takes the place of the live text.
    fn reply(
        &mut self,
        at: Timestamp,
        turn: TurnId,
        reply: u32,
        content: Vec<Block>,
        changes: &mut Vec<Change>,
    ) {
        let live = self
            .live
            .take_if(|live| live.turn == turn && live.place.0 == reply);
        let (mut shown, mut thought) = live.map_or((None, None), |l| (l.entry, l.thought_entry));
        // The call worked in the end.
        if let Some(retry) = self.retry.take() {
            self.set(retry, Entry::Gone, changes);
        }
        let seconds = seconds_between(self.last_at, at);
        let summaries = content.iter().filter_map(|block| match block {
            Block::Reasoning { summary, .. } => Some(readable(summary)),
            _ => None,
        });
        let summaries: Vec<String> = summaries.collect();
        if !summaries.is_empty() {
            let parts = summaries.iter().map(String::as_str);
            let parts: Vec<&str> = parts.filter(|part| !part.is_empty()).collect();
            let entry = Entry::Thought {
                text: parts.join("\n\n"),
                seconds: Some(seconds),
            };
            match thought.take() {
                Some(at) => self.set(at, entry, changes),
                None => drop(self.push(entry, changes)),
            }
        }
        for block in content {
            match block {
                Block::Text { text, .. } => {
                    if !text.is_empty() {
                        self.last_text = text.clone();
                    }
                    match shown.take() {
                        Some(at) => self.set(at, Entry::Assistant(text), changes),
                        None if text.is_empty() => {}
                        None => drop(self.push(Entry::Assistant(text), changes)),
                    }
                }
                Block::ToolCall {
                    id,
                    name,
                    arguments,
                } => {
                    let tool = Tool::new(readable(&name), &arguments, Some(at));
                    self.names.insert(id.clone(), tool.name.clone());
                    let place = self.add_call(tool, changes);
                    self.calls.insert(id, place);
                }
                Block::Reasoning { .. } => {}
            }
        }
        // The text and the thoughts of an attempt that failed.
        for left in [shown, thought].into_iter().flatten() {
            self.set(left, Entry::Gone, changes);
        }
    }

    /// Puts a call at the end. One that only looks joins the row of the calls before it.
    fn add_call(&mut self, tool: Tool, changes: &mut Vec<Change>) -> Place {
        if tool.kind() != Kind::Read {
            let entry = self.push(Entry::Tool(tool), changes);
            return Place { entry, part: 0 };
        }
        let last = self.entries.len().wrapping_sub(1);
        if let Some(Entry::Reads(tools)) = self.entries.last_mut() {
            tools.push(tool);
            let part = tools.len() - 1;
            changes.push(Change::Changed(last));
            return Place { entry: last, part };
        }
        let entry = self.push(Entry::Reads(vec![tool]), changes);
        Place { entry, part: 0 }
    }
}

#[cfg(test)]
mod tests {
    use contract_agent::{ReplySnapshot, ToolCall, UserInput};
    use contract_llm::Cost;
    use contract_tools::ToolOutput;
    use serde_json::json;

    use super::*;

    fn at(seconds: u64, event: SessionEvent) -> SessionItem {
        SessionItem::Durable {
            seq: 1,
            at: Timestamp(seconds * 1000),
            event,
        }
    }

    fn durable(event: SessionEvent) -> SessionItem {
        at(0, event)
    }

    fn delta(attempt: u32, offset: u64, text: &str) -> SessionItem {
        SessionItem::Live(LiveEvent::AssistantDelta {
            turn: TurnId::new("t"),
            reply: 0,
            attempt,
            offset,
            text: text.into(),
        })
    }

    fn thought(attempt: u32, text: &str) -> SessionItem {
        SessionItem::Live(LiveEvent::ReasoningDelta {
            turn: TurnId::new("t"),
            reply: 0,
            attempt,
            offset: 0,
            text: text.into(),
        })
    }

    fn message(content: Vec<Block>) -> SessionEvent {
        SessionEvent::AssistantMessage {
            turn: TurnId::new("t"),
            reply: 0,
            origin: None,
            content,
            usage: Usage::default(),
            incomplete: false,
        }
    }

    fn reply(content: Vec<Block>) -> SessionItem {
        durable(message(content))
    }

    fn text(text: &str) -> Block {
        Block::Text {
            text: text.into(),
            phase: None,
        }
    }

    fn call(id: &str, name: &str, arguments: Value) -> Block {
        Block::ToolCall {
            id: ToolCallId::new(id),
            name: name.into(),
            arguments: arguments.to_string(),
        }
    }

    fn result(id: &str, output: ToolOutput) -> SessionEvent {
        SessionEvent::ToolResult {
            turn: TurnId::new("t"),
            call: ToolCallId::new(id),
            output,
        }
    }

    fn started() -> SessionEvent {
        SessionEvent::TurnStarted {
            turn: TurnId::new("t"),
            key: RequestKey("k".into()),
        }
    }

    fn user(text: &str, queued: Option<&str>) -> SessionEvent {
        SessionEvent::UserMessage {
            input: UserInput::new(text),
            queued: queued.map(QueuedId::new),
        }
    }

    fn tool(all: &Transcript, at: usize) -> Tool {
        match &all.entries()[at] {
            Entry::Tool(tool) => tool.clone(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_whole_reply_takes_the_place_of_the_live_text() {
        let mut all = Transcript::default();
        assert_eq!(all.apply(delta(0, 0, "He")), [Change::New]);
        assert_eq!(all.apply(delta(0, 2, "llo")), [Change::Changed(0)]);
        // The same again, and a gap.
        assert_eq!(all.apply(delta(0, 0, "Hello")), [Change::Changed(0)]);
        assert_eq!(all.apply(delta(0, 9, "x")), []);
        assert_eq!(all.entries(), [Entry::Assistant("Hello".into())]);
        // The next attempt starts again in the same place, and the first one is late.
        all.apply(delta(1, 0, "Bye"));
        assert_eq!(all.apply(delta(0, 5, "!")), []);
        assert_eq!(all.entries(), [Entry::Assistant("Bye".into())]);
        all.apply(SessionItem::Snapshot(Some(ReplySnapshot {
            turn: TurnId::new("t"),
            reply: 0,
            attempt: 1,
            text: "Bye bye".into(),
        })));
        assert_eq!(all.entries(), [Entry::Assistant("Bye bye".into())]);
        all.apply(reply(vec![text("Bye bye!")]));
        assert_eq!(all.entries(), [Entry::Assistant("Bye bye!".into())]);
    }

    #[test]
    fn the_thoughts_of_a_reply_have_a_row() {
        let mut all = Transcript::default();
        all.apply(at(10, user("hi", None)));
        all.apply(at(10, started()));
        all.apply(thought(0, "The user "));
        all.apply(thought(0, "says hi."));
        all.apply(delta(0, 0, "Hi!"));
        let live = Entry::Thought {
            text: "The user says hi.".into(),
            seconds: None,
        };
        assert_eq!(all.entries()[1..], [live, Entry::Assistant("Hi!".into())]);

        // The log has the whole of it, and when the reply was done.
        let reasoning = |summary: &str| Block::Reasoning {
            data: json!(1),
            summary: summary.into(),
        };
        let content = vec![reasoning("The user says hi."), reasoning(""), text("Hi!")];
        all.apply(at(16, message(content)));
        let done = Entry::Thought {
            text: "The user says hi.".into(),
            seconds: Some(6),
        };
        assert_eq!(all.entries()[1..], [done, Entry::Assistant("Hi!".into())]);

        // Reasoning without anything to read still says how long it took, and a reply
        // without reasoning has no such row.
        let mut all = Transcript::default();
        all.apply(at(1, started()));
        all.apply(at(4, message(vec![reasoning(""), text("a")])));
        all.apply(at(5, message(vec![text("b")])));
        let empty = Entry::Thought {
            text: String::new(),
            seconds: Some(3),
        };
        let texts = [Entry::Assistant("a".into()), Entry::Assistant("b".into())];
        assert_eq!(all.entries()[0], empty);
        assert_eq!(all.entries()[1..], texts);
    }

    #[test]
    fn a_call_that_starts_again_says_why() {
        let mut all = Transcript::default();
        all.apply(durable(started()));
        all.apply(thought(0, "Hm"));
        all.apply(delta(0, 0, "lost"));
        all.apply(SessionItem::Live(LiveEvent::Retrying {
            turn: TurnId::new("t"),
            reply: 0,
            attempt: 1,
            error: "busy".into(),
            wait_ms: 2000,
        }));
        let retry = Entry::Retry {
            error: "busy".into(),
            wait_ms: 2000,
        };
        let empty = Entry::Thought {
            text: String::new(),
            seconds: None,
        };
        // What the first attempt wrote is gone at once.
        assert_eq!(
            all.entries(),
            [empty, Entry::Assistant(String::new()), retry]
        );
        all.apply(delta(1, 0, "better"));
        all.apply(reply(vec![text("better")]));
        let expected = [Entry::Gone, Entry::Assistant("better".into()), Entry::Gone];
        assert_eq!(all.entries(), expected);
    }

    #[test]
    fn a_call_with_an_approval() {
        let mut all = Transcript::default();
        all.apply(reply(vec![
            text("I look."),
            call("c", "shell", json!({"command": "ls"})),
        ]));
        assert_eq!(tool(&all, 1).state, ToolState::Running);
        let ask = |approval: &str, id: &str, parent: Option<&str>| {
            durable(SessionEvent::ApprovalRequested {
                approval: ApprovalId::new(approval),
                turn: TurnId::new("t"),
                call: ToolCall {
                    id: ToolCallId::new(id),
                    name: "shell".into(),
                    // Shown in another order, this looks harmless.
                    arguments: json!({"command": "rm \u{202e}x"}),
                },
                parent: parent.map(ToolCallId::new),
                offers: vec![Rule {
                    tool: "shell".into(),
                    prefix: Some("rm".into()),
                }],
            })
        };
        let answer = |approval: &str, answer| {
            durable(SessionEvent::ApprovalResolved {
                approval: ApprovalId::new(approval),
                answer,
            })
        };
        all.apply(ask("a", "c", None));
        let asked = tool(&all, 1);
        let ToolState::Asking {
            approval,
            offers,
            from,
        } = &asked.state
        else {
            panic!("{:?}", asked.state);
        };
        assert_eq!((approval.as_str(), offers.len(), from), ("a", 1, &None));
        // The call as it will run, which a hook can have changed.
        assert_eq!(asked.arguments, "{\n  \"command\": \"rm x\"\n}");
        assert_eq!(asked.headline(), "rm x");
        all.apply(answer("a", Answer::approve()));
        assert_eq!(tool(&all, 1).state, ToolState::Running);
        // A call inside of this one has its own entry, and says where it comes from.
        all.apply(ask("b", "inner", Some("c")));
        let ToolState::Asking { from, .. } = tool(&all, 2).state else {
            panic!("not asking");
        };
        assert_eq!(from.as_deref(), Some("shell"));
        let note = Some(" use trash ".to_string());
        all.apply(answer("b", Answer::Reject { note }));
        assert_eq!(tool(&all, 2).state, ToolState::Failed);
        assert_eq!(tool(&all, 2).output, "rejected: use trash");
        all.apply(at(7, result("c", ToolOutput::ok("é".repeat(MAX_OUTPUT)))));
        let done = tool(&all, 1);
        assert_eq!(
            (done.state.clone(), done.seconds),
            (ToolState::Done, Some(7))
        );
        assert!(
            done.output.ends_with("… and 20000 more bytes"),
            "{}",
            done.output.len()
        );
        assert_eq!(all.apply(SessionItem::Reset), [Change::Cleared]);
        assert!(all.entries().is_empty());
    }

    #[test]
    fn calls_that_only_look_share_a_row() {
        let mut all = Transcript::default();
        let read = |id: &str, path: &str| call(id, "read_file", json!({"path": path}));
        all.apply(reply(vec![read("1", "a.rs"), read("2", "b.rs")]));
        let Entry::Reads(tools) = &all.entries()[0] else {
            panic!("{:?}", all.entries());
        };
        assert_eq!(reads_headline(tools), "Read 2 files");
        assert_eq!(reads_headline(&tools[..1]), "Read a.rs");
        // The next reply goes on with it, and each call gets its own result.
        let more = vec![
            call("3", "list_dir", json!({})),
            call("4", "shell", json!({})),
        ];
        assert_eq!(all.apply(reply(more)), [Change::Changed(0), Change::New]);
        all.apply(durable(result("2", ToolOutput::error("no such file"))));
        all.apply(durable(result("3", ToolOutput::ok("src/"))));
        let Entry::Reads(tools) = &all.entries()[0] else {
            panic!("{:?}", all.entries());
        };
        assert_eq!(reads_headline(tools), "Looked 3 times");
        let states: Vec<&str> = tools.iter().map(Tool::state_text).collect();
        assert_eq!(states, ["running", "failed", "done"]);
        assert_eq!(tools[2].headline(), "Listed .");
        // Something else in between starts a new row.
        all.apply(reply(vec![text("Now"), read("5", "c.rs")]));
        assert!(matches!(&all.entries()[3], Entry::Reads(tools) if tools.len() == 1));
    }

    #[test]
    fn a_change_of_a_file_counts_its_lines() {
        assert_eq!(changed_lines("a\nb\nc\n", "a\nx\nc\nd\n"), (2, 1));
        assert_eq!(changed_lines("", "a\nb\n"), (2, 0));
        assert_eq!(changed_lines("a\nb\n", "a\nb\n"), (0, 0));
        assert_eq!(changed_lines("a\nb", ""), (0, 2));
        let long = "x\n".repeat(MAX_DIFF_LINES + 1);
        assert_eq!(changed_lines(&long, "y\n"), (1, MAX_DIFF_LINES + 1));
        let lines = diff_lines("a\nb\nc\n", "a\nx\nc\nd\n");
        let shown: Vec<String> = lines
            .iter()
            .map(|(sign, text)| {
                let mark = match sign {
                    Sign::Same => ' ',
                    Sign::Added => '+',
                    Sign::Removed => '-',
                };
                format!("{mark}{text}")
            })
            .collect();
        assert_eq!(shown, [" a", "-b", "+x", " c", "+d"]);
        assert_eq!(diff_lines("", "a\n"), [(Sign::Added, "a".to_string())]);
        // Too large to compare: all of the old text goes, and all of the new one comes.
        let large = diff_lines(&"x\n".repeat(700), &"x\n".repeat(700));
        assert_eq!(large.len(), 1400);
        assert_eq!(large[0].0, Sign::Removed);

        let mut all = Transcript::default();
        let edit = json!({"path": "src/a.rs", "old": "one\ntwo\n", "new": "one\n2\n3\n"});
        let write = json!({"path": "b.txt", "content": "x\ny\n"});
        all.apply(reply(vec![
            call("1", "edit_file", edit),
            call("2", "write_file", write),
            Block::ToolCall {
                id: ToolCallId::new("3"),
                name: "edit_file".into(),
                arguments: "{broken".into(),
            },
        ]));
        assert_eq!(tool(&all, 0).headline(), "Edited src/a.rs +2 -1");
        assert_eq!(tool(&all, 1).headline(), "Wrote b.txt +2 -0");
        assert_eq!(
            tool(&all, 1).change(),
            Some((String::new(), "x\ny\n".into()))
        );
        // What is not JSON is shown as it is.
        assert_eq!(tool(&all, 2).headline(), "Edited .");
        assert_eq!(tool(&all, 2).arguments, "{broken");
        assert_eq!(tool(&all, 0).kind(), Kind::Edit);
    }

    #[test]
    fn a_command_shows_what_it_prints() {
        let mut all = Transcript::default();
        let run = call("c", "shell", json!({"command": "make\ntest"}));
        all.apply(at(1, message(vec![run])));
        for line in ["one\n", "two\n", "three\n"] {
            all.apply(SessionItem::Live(LiveEvent::ToolProgress {
                turn: TurnId::new("t"),
                call: ToolCallId::new("c"),
                text: line.into(),
            }));
        }
        let running = tool(&all, 0);
        assert_eq!(running.headline(), "make");
        assert_eq!(running.tail(2), "two\nthree");
        assert_eq!(running.tail(9), "one\ntwo\nthree");
        all.apply(at(126, result("c", ToolOutput::error("exit 2"))));
        let done = tool(&all, 0);
        assert_eq!((done.state_text(), done.seconds), ("failed", Some(125)));
        assert_eq!(duration(125), "2m 05s");
        assert_eq!(duration(7), "7s");
        assert_eq!(duration(3725), "1h 02m");
    }

    #[test]
    fn a_turn_ends_with_what_it_took() {
        let mut all = Transcript::default();
        all.apply(at(100, user("go", None)));
        all.apply(at(100, started()));
        let usage = Usage {
            input: 12_300,
            output: 345,
            cost: Some(Cost { usd: 0.0123 }),
            ..Usage::default()
        };
        let mut said = message(vec![text("First."), call("c", "shell", json!({}))]);
        if let SessionEvent::AssistantMessage { usage: of_call, .. } = &mut said {
            *of_call = usage;
        }
        all.apply(at(103, said));
        assert_eq!(all.context, 12_645);
        all.apply(at(104, result("c", ToolOutput::ok(""))));
        all.apply(at(108, message(vec![text("All done.")])));
        let ended = |outcome| SessionEvent::TurnEnded {
            turn: TurnId::new("t"),
            outcome,
            usage,
        };
        all.apply(at(109, ended(TurnOutcome::Completed)));
        let footer = Footer {
            seq: 1,
            turn: TurnId::new("t"),
            seconds: 9,
            usage,
            problem: None,
            is_error: false,
            reply: "All done.".into(),
        };
        assert_eq!(all.entries().last(), Some(&Entry::Footer(footer)));
        assert_eq!(all.turn, None);
        assert_eq!(tokens(12_300), "12.3k");
        assert_eq!(tokens(345), "345");
        assert_eq!(tokens(2_500_000), "2.50M");

        all.apply(at(200, started()));
        let reason = "the provider said no".to_string();
        all.apply(at(201, ended(TurnOutcome::Failed { reason })));
        let Some(Entry::Footer(footer)) = all.entries().last() else {
            panic!("no footer");
        };
        assert_eq!(
            footer.problem.as_deref(),
            Some("Failed: the provider said no")
        );
        assert!(footer.is_error && footer.reply.is_empty());
    }

    #[test]
    fn the_inputs_that_wait() {
        let mut all = Transcript::default();
        let queued = |id: &str, how| SessionEvent::InputQueued {
            queued: QueuedId::new(id),
            input: UserInput::new(id),
            key: RequestKey(id.into()),
            how,
        };
        let back = |id: &str, reason| SessionEvent::InputUnqueued {
            queued: QueuedId::new(id),
            reason,
        };
        all.apply(durable(user("first", None)));
        for (id, how) in [
            ("a", QueueKind::Queue),
            ("b", QueueKind::Steer),
            ("c", QueueKind::Queue),
            ("d", QueueKind::Queue),
        ] {
            all.apply(durable(queued(id, how)));
        }
        // One goes into the turn, one is taken back, and the turn stops with the rest.
        all.apply(durable(user("b", Some("b"))));
        all.apply(durable(back("a", UnqueueReason::User)));
        let waiting: Vec<&str> = all.queue.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(waiting, ["c", "d"]);
        all.apply(durable(back("c", UnqueueReason::TurnStopped)));
        all.apply(durable(back("d", UnqueueReason::TurnStopped)));
        // Twice changes nothing.
        all.apply(durable(back("d", UnqueueReason::TurnStopped)));
        assert!(all.queue.is_empty());
        let returned: Vec<(&str, UnqueueReason)> = all
            .returned
            .iter()
            .map(|back| {
                assert_eq!(back.key.0, back.text, "the key of the request comes back");
                (back.text.as_str(), back.reason)
            })
            .collect();
        let expected = [
            ("a", UnqueueReason::User),
            ("c", UnqueueReason::TurnStopped),
            ("d", UnqueueReason::TurnStopped),
        ];
        assert_eq!(returned, expected);
        assert_eq!(all.sent, ["first", "b"]);
        let users = [Entry::User("first".into()), Entry::User("b".into())];
        assert_eq!(all.entries(), users);
    }

    #[test]
    fn another_model_is_a_line() {
        let mut all = Transcript::default();
        let model: ModelId = "p/m".parse().unwrap();
        let changed = |model: Option<ModelId>, effort: Option<&str>| SessionEvent::ModelChanged {
            model,
            effort: effort.map(|effort| Effort(effort.into())),
        };
        // Before anything was said, it is only a setting.
        all.apply(durable(changed(Some(model.clone()), None)));
        assert!(all.entries().is_empty());
        all.apply(durable(user("hi", None)));
        all.apply(durable(changed(Some(model.clone()), Some("high"))));
        all.apply(durable(changed(None, None)));
        all.apply(durable(SessionEvent::ModeChanged { mode: Mode::Full }));
        let lines = ["Now with p/m, effort high", "Now with the default model"];
        let dividers = lines.map(|line| Entry::Divider(line.to_string()));
        assert_eq!(all.entries()[1..], dividers);
        let settings = (all.model.clone(), all.effort.clone(), all.mode);
        assert_eq!(settings, (None, None, Mode::Full));
    }
}
