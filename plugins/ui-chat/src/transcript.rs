//! What a conversation looks like, made from the events of its session.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use contract_agent::{
    AgentId, Answer, ApprovalId, Effort, Image, LiveEvent, Mode, ModelId, Question, QuestionId,
    QueueKind, QueuedId, Reply, RequestKey, Rule, Seq, SessionEvent, SessionId, SessionItem,
    SubsessionOutcome, Timestamp, ToolCallId, TurnId, TurnOutcome, UnqueueReason, Usage,
};
use contract_llm::{Block, SearchStatus};
use serde_json::Value;

/// The most of one output that is shown, in bytes.
const MAX_OUTPUT: usize = 20_000;

/// The tools that only look. Calls of them that follow each other become one row.
const READ_ONLY: [&str; 5] = ["read_file", "list_dir", "read_output", "grep", "glob"];

/// The tools of `tool-plan`, `tool-ask` and `tool-task` whose calls have another row than
/// the call itself.
const UPDATE_PLAN: &str = "update_plan";
const PROPOSE_PLAN: &str = "propose_plan";
const ASK_USER: &str = "ask_user";
const TASK: &str = "task";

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
        /// The question is whether a plan is good.
        is_plan: bool,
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
    WebSearch {
        status: SearchStatus,
        query: Option<String>,
    },
    /// Calls that only look, one after another.
    Reads {
        /// What the model thought before them, and for how long.
        thought: Option<(String, u64)>,
        tools: Vec<Tool>,
    },
    Child {
        session: SessionId,
        agent: String,
        /// What it should do. `None` when the log does not say.
        task: Option<String>,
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
    /// The row that opens and closes the work of a finished turn.
    Work(WorkSummary),
    /// A row that is not needed any more. It takes no room.
    Gone,
}

/// The work of a finished turn, folded under one row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkGroup {
    /// The entries of the turn that belong to its work, in order.
    entries: Vec<usize>,
    /// How long the turn took, in seconds.
    pub seconds: u64,
}

/// Counts of the calls in the folded rows. The footer has the actual change to the
/// workspace, which can also include edits made by a command or by the user.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkSummary {
    pub seconds: u64,
    pub files: usize,
    pub commands: usize,
    pub reads: usize,
    pub searches: usize,
    pub failed: usize,
}

/// One row of what the view shows, when the work of finished turns can be folded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LayoutItem {
    /// The entry at this place in `Transcript::entries`.
    Entry(usize),
    /// The summary row of this finished turn's work.
    Work(usize),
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
    /// How many lines the result has, also when it is cut here.
    pub lines: usize,
    pub state: ToolState,
    /// How long the call took, in milliseconds.
    pub took: Option<u64>,
    pub started: Option<Timestamp>,
    /// The turn of the call has ended.
    pub is_over: bool,
}

/// A step of the plan of the agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub text: String,
    pub state: StepState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepState {
    ToDo,
    Now,
    Done,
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
    /// Create or refresh the work summary, preserving its open state.
    Work(usize),
    /// All entries are gone.
    Cleared,
}

/// The reply in progress.
struct Live {
    turn: TurnId,
    /// Counts the replies of the turn and the attempts.
    place: (u32, u32),
    /// Bytes received across both rows. Offsets count the whole reply.
    received: usize,
    entry: Option<usize>,
    answer: Option<usize>,
    commentary: bool,
    thought: String,
    thought_entry: Option<usize>,
    searches: HashMap<String, usize>,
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
    /// A provisional group is reused when the turn ends.
    active_work: Option<usize>,
    answers: Vec<usize>,
    last_commentary: Option<usize>,
    works: Vec<WorkGroup>,
    /// The group of work that each entry belongs to, if any.
    work_of: Vec<Option<usize>>,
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
    /// The entry with the plan of the running turn. A new version takes its place.
    plan: Option<usize>,
    approvals: HashMap<ApprovalId, Place>,
    children: HashMap<SessionId, usize>,
    /// The row that says that a model call starts again.
    retry: Option<usize>,
    /// The turn that runs.
    pub turn: Option<TurnId>,
    turn_started: Option<Timestamp>,
    /// The entry where the work of the running turn starts.
    turn_from: Option<usize>,
    /// The time of the last event of the turn. A reply took the time since then.
    last_at: Option<Timestamp>,
    /// The last text of the model in the turn.
    last_text: String,
    pub agent: Option<AgentId>,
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
    /// The model of the last reply.
    pub answered_by: Option<ModelId>,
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

fn millis_between(from: Option<Timestamp>, to: Timestamp) -> u64 {
    from.map_or(0, |from| to.0.saturating_sub(from.0))
}

fn seconds_between(from: Option<Timestamp>, to: Timestamp) -> u64 {
    millis_between(from, to) / 1000
}

/// How long a call took. A short one has a digit after the point: `2.1s`.
pub fn took(millis: u64) -> String {
    match millis {
        0..10_000 => format!("{:.1}s", millis as f64 / 1000.0),
        _ => duration(millis / 1000),
    }
}

/// The time that something runs already, like a clock: `0:18`.
pub fn clock(seconds: u64) -> String {
    match seconds {
        0..3600 => format!("{}:{:02}", seconds / 60, seconds % 60),
        _ => {
            let (hours, minutes) = (seconds / 3600, seconds % 3600 / 60);
            format!("{hours}:{minutes:02}:{:02}", seconds % 60)
        }
    }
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
    let (count, unit) = match count {
        0..1000 => return count.to_string(),
        1000..1_000_000 => (count as f64 / 1e3, "k"),
        _ => (count as f64 / 1e6, "M"),
    };
    let count = format!("{count:.1}");
    format!("{}{unit}", count.trim_end_matches(".0"))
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
            lines: 0,
            state: ToolState::Running,
            took: None,
            started: at,
            is_over: false,
        }
    }

    pub fn job_id(&self) -> Option<String> {
        match self.name.as_str() {
            "shell_start" | "shell_stop" => self
                .output
                .lines()
                .next()
                .and_then(|line| line.strip_prefix("job "))
                .and_then(|rest| rest.split_once(':'))
                .map(|(id, _)| id.trim().to_string())
                .filter(|id| !id.is_empty()),
            "shell_read" => self.text("id"),
            _ => None,
        }
    }

    pub fn kind(&self) -> Kind {
        match self.name.as_str() {
            "write_file" | "edit_file" => Kind::Edit,
            "shell" | "shell_start" => Kind::Shell,
            "run_script" => Kind::Script,
            name if READ_ONLY.contains(&name) => Kind::Read,
            _ => Kind::Other,
        }
    }

    pub fn text(&self, key: &str) -> Option<String> {
        self.input.get(key)?.as_str().map(readable)
    }

    /// The steps of a call that writes the plan. `None` for the other tools, and when
    /// the model wrote something else.
    pub fn plan(&self) -> Option<Vec<Step>> {
        if self.name != UPDATE_PLAN {
            return None;
        }
        let step = |step: &Value| {
            let state = match step["status"].as_str()? {
                "done" => StepState::Done,
                "in_progress" => StepState::Now,
                _ => StepState::ToDo,
            };
            let text = readable(step["text"].as_str()?);
            Some(Step { text, state })
        };
        let steps = self.input["steps"].as_array()?;
        let steps: Option<Vec<Step>> = steps.iter().map(step).collect();
        steps.filter(|steps| !steps.is_empty())
    }

    /// How a command ended, and its output without the line that says so.
    pub fn ending(&self) -> (String, &str) {
        let output = self.output.trim_end();
        let (before, last) = output.rsplit_once('\n').unwrap_or(("", output));
        let note = last.strip_prefix('[').and_then(|l| l.strip_suffix(']'));
        match (&self.state, note) {
            (ToolState::Done, Some("no output")) => ("exit 0".to_string(), before),
            (ToolState::Done, _) => ("exit 0".to_string(), output),
            (_, Some(note)) => match note.strip_prefix("exit code ") {
                Some(code) => (format!("exit {code}"), before),
                None => (note.to_string(), before),
            },
            _ if output.starts_with("rejected") => ("rejected".to_string(), output),
            _ => ("failed".to_string(), output),
        }
    }

    /// What a call that only looks is about: a path, or what it looks for.
    pub fn what_it_reads(&self) -> String {
        let path = || self.text("path").unwrap_or_else(|| ".".to_string());
        let pattern = self.text("pattern").unwrap_or_default();
        match self.name.as_str() {
            "grep" => format!("{pattern} in {}", path()),
            "glob" => pattern,
            "read_output" => String::new(),
            _ => path(),
        }
    }

    /// What a call that looks found, in a few words.
    pub fn found(&self) -> String {
        let count = |one: &str, many: &str| match self.lines {
            1 => format!("1 {one}"),
            n => format!("{n} {many}"),
        };
        match self.name.as_str() {
            "list_dir" => count("entry", "entries"),
            _ => count("line", "lines"),
        }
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
    pub fn arguments_line(&self) -> String {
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

    pub fn state_text(&self) -> &'static str {
        match self.state {
            ToolState::Running => "running",
            ToolState::Asking { .. } => "waits for you",
            ToolState::Done => "done",
            ToolState::Failed => "failed",
        }
    }
}

/// The last lines of an output, `most` of them, and how many it has.
pub fn last_lines(text: &str, most: usize) -> (String, usize) {
    let lines: Vec<&str> = text.lines().collect();
    let shown = lines[lines.len().saturating_sub(most)..].join("\n");
    (shown, lines.len())
}

/// What a row of several calls says before it is opened: `Read 2 files · listed 1
/// directory`.
pub fn reads_headline(tools: &[Tool]) -> String {
    if let [one] = tools {
        return one.headline();
    }
    // The kinds in the order of their first call.
    let mut kinds: Vec<(&str, usize)> = Vec::new();
    for tool in tools {
        let kind = match tool.name.as_str() {
            // Both look for something.
            "glob" => "grep",
            name => name,
        };
        match kinds.iter_mut().find(|(other, _)| *other == kind) {
            Some((_, count)) => *count += 1,
            None => kinds.push((kind, 1)),
        }
    }
    let part = |(kind, count): &(&str, usize)| match (*kind, *count) {
        ("read_file", 1) => "read 1 file".to_string(),
        ("read_file", n) => format!("read {n} files"),
        ("list_dir", 1) => "listed 1 directory".to_string(),
        ("list_dir", n) => format!("listed {n} directories"),
        ("grep", 1) => "searched once".to_string(),
        ("grep", 2) => "searched twice".to_string(),
        ("grep", n) => format!("searched {n} times"),
        (_, 1) => "read more of an output".to_string(),
        (_, n) => format!("read more of {n} outputs"),
    };
    let parts: Vec<String> = kinds.iter().map(part).collect();
    capitalized(&parts.join(" \u{b7} "))
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    let first = chars.next().map(|first| first.to_uppercase().to_string());
    first.unwrap_or_default() + chars.as_str()
}

/// What the row of a thought says: `Thought for 6s`.
pub fn thought_title(seconds: Option<u64>) -> String {
    match seconds {
        Some(seconds) => format!("Thought for {}", duration(seconds)),
        None => "Thinking".to_string(),
    }
}

impl WorkSummary {
    /// The file count is a separate button that opens Review.
    pub fn title(&self) -> String {
        let mut title = format!("Worked for {}", duration(self.seconds));
        for (n, one, many) in [
            (self.failed, "failed", "failed"),
            (self.commands, "command", "commands"),
            (self.reads, "read", "reads"),
            (self.searches, "search", "searches"),
        ] {
            if n > 0 {
                let what = if n == 1 { one } else { many };
                title.push_str(&format!(" \u{b7} {n} {what}"));
            }
        }
        title
    }
}

/// The same for a thought and the calls after it: `Thought for 6s · read 5 files`.
pub fn looked_title(thought: Option<u64>, tools: &[Tool]) -> String {
    let reads = reads_headline(tools);
    let Some(seconds) = thought else {
        return reads;
    };
    let mut chars = reads.chars();
    let first = chars.next().map(|first| first.to_lowercase().to_string());
    let reads = first.unwrap_or_default() + chars.as_str();
    format!("{} \u{b7} {reads}", thought_title(Some(seconds)))
}

impl Transcript {
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The work of the turns that have ended.
    pub fn works(&self) -> &[WorkGroup] {
        &self.works
    }

    /// Summarise just the entries that will open with this row. This runs when the
    /// work folds or changes, not when the view scrolls.
    pub fn summary(&self, group: usize) -> WorkSummary {
        let work = &self.works()[group];
        let mut summary = WorkSummary {
            seconds: work.seconds,
            ..WorkSummary::default()
        };
        let mut files = HashSet::new();
        for &at in &work.entries {
            let tools = match &self.entries[at] {
                Entry::Tool(tool) => std::slice::from_ref(tool),
                Entry::Reads { tools, .. } => tools.as_slice(),
                Entry::WebSearch { status, .. } => {
                    summary.searches += usize::from(*status == SearchStatus::Completed);
                    summary.failed += usize::from(*status == SearchStatus::Failed);
                    continue;
                }
                _ => continue,
            };
            for tool in tools {
                if tool.state == ToolState::Failed {
                    summary.failed += 1;
                    continue;
                }
                if tool.state != ToolState::Done {
                    continue;
                }
                match tool.kind() {
                    Kind::Edit => {
                        if let Some(path) = tool.input["path"].as_str() {
                            files.insert(path);
                        }
                    }
                    Kind::Shell => summary.commands += 1,
                    _ if matches!(tool.name.as_str(), "glob" | "grep" | "web_search") => {
                        summary.searches += 1;
                    }
                    _ if tool.name == "web_fetch" => summary.reads += 1,
                    Kind::Read => summary.reads += 1,
                    _ => {}
                }
            }
        }
        summary.files = files.len();
        summary
    }

    /// The work group that the entry at this place belongs to.
    pub fn work_of(&self, at: usize) -> Option<usize> {
        self.work_of.get(at).copied().flatten()
    }

    /// What the conversation shows, when the work of a finished turn is folded
    /// until `is_open` says that the user opened it.
    pub fn layout(&self, is_open: impl Fn(usize) -> bool) -> Vec<LayoutItem> {
        let mut items = Vec::new();
        for at in 0..self.entries.len() {
            if matches!(self.entries[at], Entry::Gone | Entry::Work(_)) {
                continue;
            }
            match self.work_of(at) {
                None => items.push(LayoutItem::Entry(at)),
                Some(group) => {
                    let work = &self.works[group];
                    if work.entries.first() == Some(&at) {
                        items.push(LayoutItem::Work(group));
                    }
                    if is_open(group) {
                        items.push(LayoutItem::Entry(at));
                    }
                }
            }
        }
        items
    }

    /// The entry with the text of the message that the event `seq` is.
    pub fn message(&self, seq: Seq) -> Option<usize> {
        let found = self.messages.iter().find(|(of, _)| *of == seq);
        found.map(|(_, entry)| *entry)
    }

    pub fn apply(&mut self, item: SessionItem) -> Vec<Change> {
        let mut changes = Vec::new();
        let previous_answer = self.streaming_answer();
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
                        Change::Work(_) | Change::Cleared => None,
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
                phase,
            }) => self.delta(
                turn,
                (reply, attempt),
                offset,
                &text,
                phase.as_deref(),
                &mut changes,
            ),
            SessionItem::Live(LiveEvent::ReasoningDelta {
                turn,
                reply,
                attempt,
                text,
                ..
            }) => self.thinks(turn, (reply, attempt), &text, &mut changes),
            SessionItem::Live(LiveEvent::WebSearch {
                turn,
                reply,
                attempt,
                id,
                status,
                query,
            }) => {
                if self.is_live(&turn, (reply, attempt), &mut changes) {
                    let live = self.live.as_mut().expect("current reply");
                    let query = query.map(|q| readable(&q));
                    let row = Entry::WebSearch { status, query };
                    if let Some(&at) = live.searches.get(&id) {
                        self.set(at, row, &mut changes);
                    } else {
                        let at = self.push(row, &mut changes);
                        self.live
                            .as_mut()
                            .expect("current reply")
                            .searches
                            .insert(id, at);
                    }
                }
            }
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
                    for (offset, text, phase) in reply.runs() {
                        self.delta(
                            reply.turn.clone(),
                            place,
                            offset as u64,
                            text,
                            phase,
                            &mut changes,
                        );
                    }
                }
            }
            SessionItem::Reset => {
                *self = Self::default();
                changes.push(Change::Cleared);
            }
        }
        // Rebuild only when the boundary or the set of rows changes, not per token.
        let answer = self.streaming_answer();
        if let Some(from) = self.turn_from
            && (previous_answer != answer || (answer.is_some() && changes.contains(&Change::New)))
        {
            let seconds = seconds_between(self.turn_started, Timestamp::now());
            let to = if answer.is_some() || !self.answers.is_empty() {
                self.entries.len()
            } else {
                from
            };
            self.fold_work(from, to, answer, seconds, &mut changes);
        }
        changes
    }

    fn streaming_answer(&self) -> Option<usize> {
        self.live.as_ref()?.answer
    }

    fn push(&mut self, entry: Entry, changes: &mut Vec<Change>) -> usize {
        self.entries.push(entry);
        self.work_of.push(None);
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
            Entry::Reads { tools, .. } => tools.get_mut(place.part),
            _ => None,
        }
    }

    /// Makes `live` the reply at `place`. Another attempt at the same reply keeps the
    /// entries, but not what is in them.
    fn start_live(&mut self, turn: TurnId, place: (u32, u32), changes: &mut Vec<Change>) {
        let mut old = self.live.take();
        // Keep progress across a snapshot of the same attempt, not a retry.
        let mut searches = HashMap::new();
        if let Some(previous) = &mut old {
            if previous.turn == turn && previous.place == place {
                searches = std::mem::take(&mut previous.searches);
            } else {
                for &at in previous.searches.values() {
                    self.set(at, Entry::Gone, changes);
                }
            }
        }
        let kept = old.filter(|live| live.turn == turn && live.place.0 == place.0);
        let (entry, thought_entry) = kept.map_or((None, None), |l| {
            if let Some(answer) = l.answer {
                self.set(answer, Entry::Gone, changes);
            }
            (l.entry, l.thought_entry)
        });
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
            received: 0,
            answer: None,
            commentary: false,
            entry,
            thought: String::new(),
            thought_entry,
            searches,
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
        phase: Option<&str>,
        changes: &mut Vec<Change>,
    ) {
        if !self.is_live(&turn, place, changes) {
            return;
        }
        let live = self.live.as_mut().expect("it was set above");
        // After a gap there is a snapshot, which starts at 0 again.
        let known = live.received.checked_sub(offset as usize);
        let Some(new) = known.and_then(|known| text.get(known..)) else {
            return;
        };
        live.received += new.len();
        let final_answer = phase == Some("final_answer");
        let row = if final_answer {
            live.answer
        } else {
            live.commentary = phase == Some("commentary");
            live.entry
        };
        if let Some(at) = row {
            if let Entry::Assistant(text) = &mut self.entries[at] {
                text.push_str(new);
                changes.push(Change::Changed(at));
            }
        } else if !new.is_empty() {
            let at = self.push(Entry::Assistant(new.to_owned()), changes);
            let live = self.live.as_mut().expect("current reply");
            if final_answer {
                live.answer = Some(at);
            } else {
                live.entry = Some(at);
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
            None if live.entry.is_some() && live.answer.is_none() => {}
            None => {
                let at = self.push(thought, changes);
                self.live.as_mut().expect("it was set above").thought_entry = Some(at);
            }
        }
    }

    fn event(&mut self, at: Timestamp, event: SessionEvent, changes: &mut Vec<Change>) {
        match event {
            SessionEvent::SessionCreated {
                agent,
                model,
                cwd,
                effort,
                mode,
                ..
            } => {
                self.agent = Some(agent);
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
                self.turn_from = Some(self.entries.len());
                self.last_at = Some(at);
                self.last_text.clear();
                self.names.clear();
                self.plan = None;
            }
            SessionEvent::AssistantMessage {
                turn,
                reply,
                origin,
                content,
                usage,
                ..
            } => {
                if let Some(origin) = origin {
                    self.answered_by = Some(origin.model);
                }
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
                // The question is a row, so its call needs none.
                let is_plan = self.take_call(PROPOSE_PLAN, changes).is_some();
                self.take_call(ASK_USER, changes);
                let entry = Entry::Asked {
                    question,
                    ask,
                    is_plan,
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
                    tool.lines = output.content.lines().count();
                    tool.took = Some(millis_between(tool.started, at));
                    tool.state = match output.is_error {
                        true => ToolState::Failed,
                        false => ToolState::Done,
                    };
                    changes.push(Change::Changed(place.entry));
                }
                self.last_at = Some(at);
            }
            SessionEvent::ChildSessionStarted { session, agent, .. } => {
                let task = self.take_call(TASK, changes);
                let entry = Entry::Child {
                    session: session.clone(),
                    agent: readable(agent.as_str()),
                    task: task.and_then(|task| task.text("task")),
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
                if let Some(live) = self.live.take() {
                    if let Some(answer) = live.answer {
                        self.answers.push(answer);
                    } else if live.commentary {
                        self.last_commentary = live.entry;
                    }
                    self.stop_searches(&live, changes);
                }
                if let Some(retry) = self.retry.take() {
                    self.set(retry, Entry::Gone, changes);
                }
                self.stop_calls(changes);
                let (problem, is_error) = match ended {
                    TurnOutcome::Completed => (None, false),
                    TurnOutcome::Cancelled { reason } => {
                        (Some(readable(&format!("Cancelled: {reason}"))), false)
                    }
                    TurnOutcome::Failed { reason } => {
                        (Some(readable(&format!("Failed: {reason}"))), true)
                    }
                };
                let seconds = seconds_between(self.turn_started.take(), at);
                let from = self.turn_from.take().unwrap_or_else(|| {
                    self.entries
                        .iter()
                        .rposition(|entry| matches!(entry, Entry::Footer(_)))
                        .map_or(0, |at| at + 1)
                });
                let to = self.entries.len();
                // A thought can arrive after the streamed answer. Skip it, but
                // don't look past a tool call for an earlier progress message.
                let mut answer = None;
                for at in (from..to).rev() {
                    match &self.entries[at] {
                        Entry::Gone | Entry::Thought { .. } => continue,
                        Entry::Assistant(_) => {
                            if self.answers.is_empty() && self.last_commentary != Some(at) {
                                answer = Some(at);
                            }
                            break;
                        }
                        _ => break,
                    }
                }
                if !self.answers.is_empty() {
                    self.last_text = self
                        .answers
                        .iter()
                        .filter_map(|&at| match &self.entries[at] {
                            Entry::Assistant(text) => Some(text.as_str()),
                            _ => None,
                        })
                        .collect();
                }
                let footer = Footer {
                    seq: self.seq,
                    turn,
                    seconds,
                    usage,
                    problem,
                    is_error,
                    reply: std::mem::take(&mut self.last_text),
                };
                self.push(Entry::Footer(footer), changes);
                self.fold_work(from, to, answer, seconds, changes);
                self.active_work = None;
                self.answers.clear();
                self.last_commentary = None;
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

    /// Folds the work of the turn from `from` up to `to` under one row. The `answer`
    /// entry stays outside, and so do the user's messages, pictures and dividers.
    fn fold_work(
        &mut self,
        from: usize,
        to: usize,
        answer: Option<usize>,
        seconds: u64,
        changes: &mut Vec<Change>,
    ) {
        let entries: Vec<usize> = (from..to)
            .filter(|at| Some(*at) != answer && !self.answers.contains(at))
            .filter(|at| {
                !matches!(
                    self.entries[*at],
                    Entry::User(_)
                        | Entry::Pictures(_)
                        | Entry::Divider(_)
                        | Entry::Footer(_)
                        | Entry::Work(_)
                        | Entry::Gone
                )
            })
            .collect();
        let group = if let Some(group) = self.active_work {
            for &at in &self.works[group].entries {
                self.work_of[at] = None;
            }
            group
        } else if entries.is_empty() {
            return;
        } else {
            let group = self.works.len();
            self.active_work = Some(group);
            self.works.push(WorkGroup {
                entries: Vec::new(),
                seconds,
            });
            group
        };
        for &at in &entries {
            self.work_of[at] = Some(group);
        }
        self.works[group] = WorkGroup { entries, seconds };
        changes.push(Change::Work(group));
    }

    /// The turn is over. A call without a result will not get one, and the plan stays as
    /// it is.
    fn stop_calls(&mut self, changes: &mut Vec<Change>) {
        let mut left: Vec<Place> = self.calls.drain().map(|(_, place)| place).collect();
        left.sort_by_key(|place| (place.entry, place.part));
        for place in left {
            if let Some(tool) = self.tool_mut(place)
                && tool.state == ToolState::Running
            {
                tool.state = ToolState::Failed;
                changes.push(Change::Changed(place.entry));
            }
        }
        if let Some(entry) = self.plan.take()
            && let Some(tool) = self.tool_mut(Place { entry, part: 0 })
        {
            tool.is_over = true;
            changes.push(Change::Changed(entry));
        }
    }

    /// Takes the row of the oldest call of a tool away, because something else shows
    /// what it does. Returns the call.
    fn take_call(&mut self, name: &str, changes: &mut Vec<Change>) -> Option<Tool> {
        let is_it = |place: &&Place| match &self.entries[place.entry] {
            Entry::Tool(tool) => tool.name == name && tool.state == ToolState::Running,
            _ => false,
        };
        let place = self.calls.values().filter(is_it).min_by_key(|p| p.entry);
        let at = place?.entry;
        self.calls.retain(|_, place| place.entry != at);
        let taken = std::mem::replace(&mut self.entries[at], Entry::Gone);
        changes.push(Change::Changed(at));
        match taken {
            Entry::Tool(tool) => Some(tool),
            _ => None,
        }
    }

    fn unqueue(&mut self, queued: &QueuedId) -> Option<Waiting> {
        let at = self
            .queue
            .iter()
            .position(|waiting| waiting.id == *queued)?;
        Some(self.queue.remove(at))
    }

    // A truncated stream or a cancelled turn may have no terminal search event.
    fn stop_searches(&mut self, live: &Live, changes: &mut Vec<Change>) {
        for &at in live.searches.values() {
            if matches!(
                self.entries[at],
                Entry::WebSearch {
                    status: SearchStatus::Starting | SearchStatus::Searching,
                    ..
                }
            ) {
                self.set(at, Entry::Gone, changes);
            }
        }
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
        if let Some(live) = &live {
            self.stop_searches(live, changes);
        }
        let (rows, mut thought) = live.map_or(([None, None], None), |l| {
            ([l.entry, l.answer], l.thought_entry)
        });
        let mut shown = rows.into_iter().flatten();
        // The call worked in the end.
        if let Some(retry) = self.retry.take() {
            self.set(retry, Entry::Gone, changes);
        }
        let seconds = seconds_between(self.last_at, at);
        // Search citations can split a single Markdown answer across many
        // blocks. Keep it in one row when the earlier work folds away.
        let content = if content.iter().any(|b| b.web_search_data().is_some()) {
            let mut rows = Vec::new();
            for block in content {
                if block.web_search_data().is_some() {
                    continue;
                }
                match (rows.last_mut(), block) {
                    (
                        Some(Block::Text { text, phase: None }),
                        Block::Text {
                            text: more,
                            phase: None,
                        },
                    ) => {
                        text.push_str(&more);
                    }
                    (_, block) => rows.push(block),
                }
            }
            rows
        } else {
            content
        };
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
                Block::Text { text, phase } => {
                    if text.is_empty() {
                        continue;
                    }
                    if phase.as_deref() != Some("commentary") {
                        self.last_text = text.clone();
                    }
                    let row = match shown.next() {
                        Some(at) => {
                            self.set(at, Entry::Assistant(text), changes);
                            at
                        }
                        None => self.push(Entry::Assistant(text), changes),
                    };
                    match phase.as_deref() {
                        Some("final_answer") => self.answers.push(row),
                        Some("commentary") => self.last_commentary = Some(row),
                        _ => {}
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
        for left in shown.chain(thought) {
            self.set(left, Entry::Gone, changes);
        }
    }

    /// Puts a call at the end. One that only looks joins the row of the calls before it,
    /// or of the thought before it. A plan takes the place of the one before.
    fn add_call(&mut self, tool: Tool, changes: &mut Vec<Change>) -> Place {
        if tool.plan().is_some() {
            let entry = match self.plan {
                Some(at) => {
                    self.set(at, Entry::Tool(tool), changes);
                    at
                }
                None => self.push(Entry::Tool(tool), changes),
            };
            self.plan = Some(entry);
            return Place { entry, part: 0 };
        }
        if tool.kind() != Kind::Read {
            let entry = self.push(Entry::Tool(tool), changes);
            return Place { entry, part: 0 };
        }
        let last = self.entries.len().wrapping_sub(1);
        match self.entries.last_mut() {
            Some(Entry::Reads { tools, .. }) => {
                tools.push(tool);
                let part = tools.len() - 1;
                changes.push(Change::Changed(last));
                Place { entry: last, part }
            }
            Some(Entry::Thought {
                text,
                seconds: Some(seconds),
            }) => {
                let reads = Entry::Reads {
                    thought: Some((std::mem::take(text), *seconds)),
                    tools: vec![tool],
                };
                self.set(last, reads, changes);
                Place {
                    entry: last,
                    part: 0,
                }
            }
            _ => {
                let reads = Entry::Reads {
                    thought: None,
                    tools: vec![tool],
                };
                let entry = self.push(reads, changes);
                Place { entry, part: 0 }
            }
        }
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
            phase: None,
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
            phases: Vec::new(),
        })));
        assert_eq!(all.entries(), [Entry::Assistant("Bye bye".into())]);
        all.apply(reply(vec![text("Bye bye!")]));
        assert_eq!(all.entries(), [Entry::Assistant("Bye bye!".into())]);
    }

    #[test]
    fn hosted_search_updates_one_row_per_call_and_stops_with_the_reply() {
        use SearchStatus::*;
        let mut all = Transcript::default();
        let search = |id: &str, attempt, status| {
            SessionItem::Live(LiveEvent::WebSearch {
                turn: TurnId::new("t"),
                reply: 0,
                attempt,
                id: id.into(),
                status,
                query: (status == Completed).then(|| "weather".into()),
            })
        };
        assert_eq!(all.apply(search("a", 0, Starting)), [Change::New]);
        assert_eq!(all.apply(search("a", 0, Searching)), [Change::Changed(0)]);
        all.apply(search("a", 1, Starting));
        assert_eq!(all.entries()[0], Entry::Gone);
        assert!(all.apply(search("a", 0, Completed)).is_empty());
        all.apply(search("b", 1, Searching));
        assert_eq!(all.apply(search("a", 1, Completed)), [Change::Changed(1)]);
        all.apply(reply(vec![text("Answer")]));
        assert_eq!(
            all.entries(),
            [
                Entry::Gone,
                Entry::WebSearch {
                    status: Completed,
                    query: Some("weather".into())
                },
                Entry::Gone,
                Entry::Assistant("Answer".into())
            ]
        );
    }

    #[test]
    fn web_citations_stay_in_the_answer_without_a_thought_row() {
        let mut all = Transcript::default();
        all.apply(durable(started()));
        let source = Block::web_search(json!({"encrypted_index": "opaque"}));
        all.apply(reply(vec![
            text("One. "),
            source,
            text("[Two](https://example.org/)"),
            text(" Three."),
        ]));
        let whole = "One. [Two](https://example.org/) Three.";
        assert_eq!(all.entries(), [Entry::Assistant(whole.into())]);
        assert_eq!(all.last_text, whole);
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
            (done.state.clone(), done.took),
            (ToolState::Done, Some(7000))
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
        let Entry::Reads { tools, .. } = &all.entries()[0] else {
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
        let Entry::Reads { tools, .. } = &all.entries()[0] else {
            panic!("{:?}", all.entries());
        };
        assert_eq!(
            reads_headline(tools),
            "Read 2 files \u{b7} listed 1 directory"
        );
        let states: Vec<&str> = tools.iter().map(Tool::state_text).collect();
        assert_eq!(states, ["running", "failed", "done"]);
        assert_eq!(tools[2].headline(), "Listed .");
        assert_eq!(tools[2].found(), "1 entry");
        // Something else in between starts a new row.
        all.apply(reply(vec![text("Now"), read("5", "c.rs")]));
        assert!(matches!(&all.entries()[3], Entry::Reads { tools, .. } if tools.len() == 1));
    }

    #[test]
    fn a_thought_and_the_calls_after_it_share_a_row() {
        let mut all = Transcript::default();
        all.apply(at(10, started()));
        let reasoning = Block::Reasoning {
            data: json!(1),
            summary: "I look first.".into(),
        };
        let search = |id: &str, tool: &str| call(id, tool, json!({"pattern": "x"}));
        let content = vec![
            reasoning.clone(),
            call("1", "read_file", json!({"path": "a.rs"})),
            search("2", "grep"),
            search("3", "glob"),
        ];
        all.apply(at(16, message(content)));
        let Entry::Reads { thought, tools } = &all.entries()[0] else {
            panic!("{:?}", all.entries());
        };
        assert_eq!(thought, &Some(("I look first.".to_string(), 6)));
        let title = looked_title(Some(6), tools);
        assert_eq!(
            title,
            "Thought for 6s \u{b7} read 1 file \u{b7} searched twice"
        );
        // The next thought is about something else.
        all.apply(at(20, message(vec![reasoning, search("4", "grep")])));
        assert_eq!(all.entries().len(), 2);
    }

    #[test]
    fn a_new_plan_takes_the_place_of_the_one_before() {
        let mut all = Transcript::default();
        let plan = |id: &str, first: &str| {
            let steps = json!([
                {"text": "Read", "status": first},
                {"text": "Write", "status": "pending"},
            ]);
            call(id, "update_plan", json!({"steps": steps}))
        };
        all.apply(durable(started()));
        all.apply(reply(vec![plan("1", "in_progress"), text("I read.")]));
        assert_eq!(
            all.apply(reply(vec![plan("2", "done")])),
            [Change::Changed(0)]
        );
        let steps = tool(&all, 0).plan().unwrap();
        let states: Vec<StepState> = steps.iter().map(|step| step.state).collect();
        assert_eq!(states, [StepState::Done, StepState::ToDo]);
        assert!(!tool(&all, 0).is_over);
        // The next turn has a plan of its own.
        all.apply(durable(SessionEvent::TurnEnded {
            turn: TurnId::new("t"),
            outcome: TurnOutcome::Completed,
            usage: Usage::default(),
        }));
        assert!(tool(&all, 0).is_over);
        all.apply(durable(started()));
        assert_eq!(all.apply(reply(vec![plan("3", "done")])), [Change::New]);
        // What is no plan is a call like the others.
        let broken = call("4", "update_plan", json!({"steps": "all of it"}));
        assert_eq!(all.apply(reply(vec![broken])), [Change::New]);
        assert_eq!(tool(&all, 4).plan(), None);
        // The turn stops before the call has a result.
        all.apply(durable(SessionEvent::TurnEnded {
            turn: TurnId::new("t"),
            outcome: TurnOutcome::Cancelled {
                reason: "enough".into(),
            },
            usage: Usage::default(),
        }));
        assert_eq!(tool(&all, 4).state, ToolState::Failed);
    }

    #[test]
    fn a_question_and_a_task_take_the_place_of_their_call() {
        let mut all = Transcript::default();
        all.apply(reply(vec![
            call("p", "propose_plan", json!({"plan": "Raise it."})),
            call(
                "t",
                "task",
                json!({"agent": "explore", "task": "Find the limit"}),
            ),
        ]));
        let ask = Question {
            text: "Good?".into(),
            options: Vec::new(),
            multiple: false,
        };
        all.apply(durable(SessionEvent::QuestionAsked {
            question: QuestionId::new("q"),
            turn: TurnId::new("t"),
            ask,
        }));
        all.apply(durable(SessionEvent::ChildSessionStarted {
            session: SessionId::new("child"),
            agent: contract_agent::AgentId::new("explore"),
            turn: TurnId::new("t"),
        }));
        assert_eq!(all.entries()[..2], [Entry::Gone, Entry::Gone]);
        assert!(matches!(
            &all.entries()[2],
            Entry::Asked { is_plan: true, .. }
        ));
        let Entry::Child { task, .. } = &all.entries()[3] else {
            panic!("{:?}", all.entries());
        };
        assert_eq!(task.as_deref(), Some("Find the limit"));
        // The results of these calls change nothing that the user sees.
        assert_eq!(all.apply(durable(result("p", ToolOutput::ok("yes")))), []);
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
        assert_eq!(last_lines(&running.output, 2), ("two\nthree".into(), 3));
        assert_eq!(last_lines(&running.output, 9).0, "one\ntwo\nthree");
        let output = "no rule\n[exit code 2]";
        all.apply(at(126, result("c", ToolOutput::error(output))));
        let done = tool(&all, 0);
        assert_eq!((done.state_text(), done.took), ("failed", Some(125_000)));
        assert_eq!(done.ending(), ("exit 2".to_string(), "no rule"));
        for (state, output, expected) in [
            (ToolState::Done, "ok\n", ("exit 0", "ok")),
            (ToolState::Done, "[no output]", ("exit 0", "")),
            (
                ToolState::Failed,
                "[ended by signal 9]",
                ("ended by signal 9", ""),
            ),
            (
                ToolState::Failed,
                "rejected: no",
                ("rejected", "rejected: no"),
            ),
            (
                ToolState::Failed,
                "no such shell",
                ("failed", "no such shell"),
            ),
        ] {
            let ended = Tool {
                output: output.to_string(),
                state,
                ..done.clone()
            };
            let (how, rest) = ended.ending();
            assert_eq!((how.as_str(), rest), expected);
        }
        assert_eq!((took(2140), took(18_900)), ("2.1s".into(), "18s".into()));
        assert_eq!((clock(18), clock(3725)), ("0:18".into(), "1:02:05".into()));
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
        assert_eq!(
            (tokens(200_000), tokens(2_500_000)),
            ("200k".into(), "2.5M".into())
        );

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
    fn a_summary_counts_grouped_reads_and_only_files_with_successful_edits() {
        let mut all = Transcript::default();
        all.apply(at(10, started()));
        all.apply(at(
            11,
            message(vec![
                call("1", "read_file", json!({"path":"a"})),
                call("2", "read_file", json!({"path":"b"})),
                call("3", "grep", json!({"pattern":"old"})),
                call("4", "edit_file", json!({"path":"a"})),
                call("5", "edit_file", json!({"path":"a"})),
                call("6", "write_file", json!({"path":"b"})),
                call("7", "shell", json!({"command":"false"})),
                call("8", "web_search", json!({"query":"examples"})),
                call("9", "web_fetch", json!({"url":"https://example.org"})),
            ]),
        ));
        for id in ["1", "2", "3", "4", "5", "8", "9"] {
            all.apply(at(12, result(id, ToolOutput::ok(""))));
        }
        for id in ["6", "7"] {
            all.apply(at(13, result(id, ToolOutput::error("failed"))));
        }
        all.apply(at(14, message(vec![text("Check the output.")])));
        all.apply(completed());
        let summary = all.summary(0);
        assert_eq!(summary.files, 1);
        assert_eq!(
            summary.title(),
            "Worked for 7s \u{b7} 2 failed \u{b7} 3 reads \u{b7} 2 searches"
        );
    }

    #[test]
    fn the_work_of_a_finished_turn_folds() {
        let mut all = Transcript::default();
        all.apply(at(10, user("go", None)));
        all.apply(at(10, started()));
        let reasoning = Block::Reasoning {
            data: json!(1),
            summary: "I look first.".into(),
        };
        let first = message(vec![
            reasoning,
            text("I look."),
            call("c", "shell", json!({"command": "ls"})),
        ]);
        all.apply(at(13, first));
        all.apply(at(14, result("c", ToolOutput::ok("a.txt\n"))));
        all.apply(at(16, message(vec![text("All done.")])));
        let ended = SessionEvent::TurnEnded {
            turn: TurnId::new("t"),
            outcome: TurnOutcome::Completed,
            usage: Usage::default(),
        };
        assert!(all.apply(at(17, ended)).contains(&Change::Work(0)));
        let entries = all.entries();
        assert_eq!(entries.len(), 6);
        assert_eq!(all.work_of(0), None, "the user's message stays outside");
        assert_eq!(all.work_of(1), Some(0), "the thought is work");
        assert_eq!(all.work_of(2), Some(0), "an earlier reply is work");
        assert_eq!(all.work_of(3), Some(0), "a tool call is work");
        assert_eq!(all.work_of(4), None, "the last reply is the answer");
        assert_eq!(all.work_of(5), None, "the footer stays outside");
        let work = &all.works()[0];
        assert_eq!(work.entries, [1, 2, 3]);
        assert_eq!(work.seconds, 7);
        assert_eq!(all.summary(0).title(), "Worked for 7s \u{b7} 1 command");

        let folded: Vec<LayoutItem> = all.layout(|_| false);
        assert_eq!(
            folded,
            [
                LayoutItem::Entry(0),
                LayoutItem::Work(0),
                LayoutItem::Entry(4),
                LayoutItem::Entry(5),
            ]
        );
        let opened: Vec<LayoutItem> = all.layout(|_| true);
        let all_entries: Vec<LayoutItem> = (0..entries.len()).map(LayoutItem::Entry).collect();
        assert_eq!(
            opened,
            std::iter::once(LayoutItem::Entry(0))
                .chain(std::iter::once(LayoutItem::Work(0)))
                .chain(all_entries[1..].iter().copied())
                .collect::<Vec<_>>()
        );
    }

    fn phased(offset: u64, text: &str, phase: &str) -> SessionItem {
        let mut item = delta(0, offset, text);
        if let SessionItem::Live(LiveEvent::AssistantDelta { phase: p, .. }) = &mut item {
            *p = Some(phase.into());
        }
        item
    }

    fn phased_text(text: &str, phase: &str) -> Block {
        Block::Text {
            text: text.into(),
            phase: Some(phase.into()),
        }
    }

    fn completed() -> SessionItem {
        at(
            17,
            SessionEvent::TurnEnded {
                turn: TurnId::new("t"),
                outcome: TurnOutcome::Completed,
                usage: Usage::default(),
            },
        )
    }

    #[test]
    fn first_final_token_folds_work_and_late_thoughts_join_the_same_group() {
        let mut all = Transcript::default();
        all.apply(at(10, started()));
        all.apply(phased(0, "…", "commentary"));
        assert!(all.works().is_empty());
        let changes = all.apply(phased(3, "Y", "final_answer"));
        assert_eq!(changes, [Change::New, Change::Work(0)]);
        assert_eq!(
            all.layout(|_| false),
            [LayoutItem::Work(0), LayoutItem::Entry(1)]
        );
        assert_eq!(
            all.apply(phased(4, "es", "final_answer")),
            [Change::Changed(1)]
        );
        all.apply(thought(0, "Late"));
        assert_eq!(all.works()[0].entries, [0, 2]);
        assert_eq!(all.entries()[1], Entry::Assistant("Yes".into()));
        let blocks = vec![
            phased_text("…", "commentary"),
            phased_text("Yes", "final_answer"),
            Block::Reasoning {
                data: json!(1),
                summary: "Late".into(),
            },
        ];
        all.apply(reply(blocks.clone()));
        all.apply(completed());
        assert_eq!(all.works().len(), 1);
        assert_eq!(all.works()[0].seconds, 7);
        assert_eq!(
            all.layout(|_| false),
            [
                LayoutItem::Work(0),
                LayoutItem::Entry(1),
                LayoutItem::Entry(3)
            ]
        );
        assert_eq!(all.layout(|_| true).len(), 5);
        assert!(matches!(&all.entries()[3], Entry::Footer(f) if f.reply == "Yes"));

        let mut replay = Transcript::default();
        replay.apply(at(10, started()));
        replay.apply(reply(blocks));
        replay.apply(completed());
        assert_eq!(replay.works()[0].entries, [0, 1]);
        assert_eq!(replay.entries()[2], Entry::Assistant("Yes".into()));
    }

    #[test]
    fn snapshot_restores_phase_boundaries_and_retry_reopens_work() {
        let mut all = Transcript::default();
        all.apply(at(10, started()));
        all.apply(SessionItem::Snapshot(Some(ReplySnapshot {
            turn: TurnId::new("t"),
            reply: 0,
            attempt: 0,
            text: "…Y".into(),
            phases: vec![
                (0, Some("commentary".into())),
                (3, Some("final_answer".into())),
            ],
        })));
        all.apply(phased(4, "es", "final_answer"));
        assert_eq!(all.entries()[1], Entry::Assistant("Yes".into()));
        assert_eq!(all.works()[0].entries, [0]);
        all.apply(SessionItem::Live(LiveEvent::Retrying {
            turn: TurnId::new("t"),
            reply: 0,
            attempt: 1,
            error: "busy".into(),
            wait_ms: 1000,
        }));
        assert!(!all.layout(|_| false).contains(&LayoutItem::Work(0)));
        all.apply(delta(1, 0, "Retry"));
        assert_eq!(all.work_of(0), None);
        all.apply(reply(vec![text("Retry")]));
        all.apply(completed());
        assert_eq!(
            all.layout(|_| false),
            [LayoutItem::Entry(0), LayoutItem::Entry(3)]
        );
    }

    #[test]
    fn commentary_is_never_the_final_answer() {
        let mut all = Transcript::default();
        all.apply(at(10, started()));
        all.apply(reply(vec![phased_text("Checking", "commentary")]));
        all.apply(completed());
        assert_eq!(all.works()[0].entries, [0]);
        assert!(matches!(&all.entries()[1], Entry::Footer(f) if f.reply.is_empty()));
    }

    #[test]
    fn a_thought_after_streamed_text_folds_without_hiding_the_answer() {
        let mut all = Transcript::default();
        all.apply(durable(started()));
        all.apply(SessionItem::Live(LiveEvent::WebSearch {
            turn: TurnId::new("t"),
            reply: 0,
            attempt: 0,
            id: "search".into(),
            status: SearchStatus::Completed,
            query: Some("weather".into()),
        }));
        all.apply(delta(0, 0, "Sunny."));
        all.apply(thought(0, "Checked."));
        all.apply(reply(vec![
            text("Sunny."),
            Block::Reasoning {
                data: json!(1),
                summary: "Checked.".into(),
            },
        ]));
        all.apply(durable(SessionEvent::TurnEnded {
            turn: TurnId::new("t"),
            outcome: TurnOutcome::Completed,
            usage: Usage::default(),
        }));

        assert_eq!(all.entries()[1], Entry::Assistant("Sunny.".into()));
        assert_eq!(all.works()[0].entries, [0, 2]);
        assert_eq!(
            all.layout(|_| false),
            [
                LayoutItem::Work(0),
                LayoutItem::Entry(1),
                LayoutItem::Entry(3)
            ]
        );
    }

    #[test]
    fn a_turn_without_work_has_no_summary() {
        let mut all = Transcript::default();
        all.apply(at(1, user("hi", None)));
        all.apply(at(1, started()));
        all.apply(at(2, message(vec![text("Hello.")])));
        all.apply(at(
            3,
            SessionEvent::TurnEnded {
                turn: TurnId::new("t"),
                outcome: TurnOutcome::Completed,
                usage: Usage::default(),
            },
        ));
        assert!(all.works().is_empty());
        let shown: Vec<LayoutItem> = all.layout(|_| false);
        let all_entries: Vec<LayoutItem> =
            (0..all.entries().len()).map(LayoutItem::Entry).collect();
        assert_eq!(shown, all_entries);
    }

    #[test]
    fn a_failed_turn_folds_its_work_without_an_answer() {
        let mut all = Transcript::default();
        all.apply(at(1, user("go", None)));
        all.apply(at(1, started()));
        all.apply(at(
            2,
            message(vec![
                text("I try."),
                call("c", "shell", json!({"command": "ls"})),
            ]),
        ));
        all.apply(at(
            5,
            SessionEvent::TurnEnded {
                turn: TurnId::new("t"),
                outcome: TurnOutcome::Failed {
                    reason: "no".into(),
                },
                usage: Usage::default(),
            },
        ));
        assert_eq!(all.works()[0].entries, [1, 2]);
        let shown: Vec<LayoutItem> = all.layout(|_| false);
        assert_eq!(
            shown,
            [
                LayoutItem::Entry(0),
                LayoutItem::Work(0),
                LayoutItem::Entry(3),
            ]
        );
        let Some(Entry::Footer(footer)) = all.entries().last() else {
            panic!("no footer");
        };
        assert!(footer.is_error);
        assert_eq!(footer.seconds, 4);
    }

    #[test]
    fn questions_and_children_are_part_of_the_work() {
        let mut all = Transcript::default();
        all.apply(at(1, user("go", None)));
        all.apply(at(1, started()));
        let ask = Question {
            text: "Which?".into(),
            options: Vec::new(),
            multiple: false,
        };
        all.apply(at(
            2,
            SessionEvent::QuestionAsked {
                question: QuestionId::new("q"),
                turn: TurnId::new("t"),
                ask,
            },
        ));
        all.apply(at(
            3,
            SessionEvent::ChildSessionStarted {
                session: SessionId::new("child"),
                agent: contract_agent::AgentId::new("explore"),
                turn: TurnId::new("t"),
            },
        ));
        all.apply(at(
            4,
            SessionEvent::ChildSessionEnded {
                session: SessionId::new("child"),
                outcome: SubsessionOutcome::Unused,
            },
        ));
        all.apply(at(
            5,
            SessionEvent::TurnEnded {
                turn: TurnId::new("t"),
                outcome: TurnOutcome::Completed,
                usage: Usage::default(),
            },
        ));
        assert_eq!(all.works()[0].entries, [1, 2]);
        let shown: Vec<LayoutItem> = all.layout(|_| false);
        assert_eq!(
            shown,
            [
                LayoutItem::Entry(0),
                LayoutItem::Work(0),
                LayoutItem::Entry(3),
            ]
        );
    }

    #[test]
    fn a_steer_stays_outside_the_work_of_its_turn() {
        let mut all = Transcript::default();
        all.apply(at(1, user("go", None)));
        all.apply(at(1, started()));
        all.apply(at(
            2,
            message(vec![call("c", "shell", json!({"command": "ls"}))]),
        ));
        all.apply(at(3, user("and this", None)));
        all.apply(at(4, result("c", ToolOutput::ok("a.txt\n"))));
        all.apply(at(5, message(vec![text("Done.")])));
        all.apply(at(
            6,
            SessionEvent::TurnEnded {
                turn: TurnId::new("t"),
                outcome: TurnOutcome::Completed,
                usage: Usage::default(),
            },
        ));
        let work = &all.works()[0];
        assert_eq!(work.entries, [1], "the steer message is not work");
        let shown: Vec<LayoutItem> = all.layout(|_| false);
        assert_eq!(
            shown,
            [
                LayoutItem::Entry(0),
                LayoutItem::Work(0),
                LayoutItem::Entry(2),
                LayoutItem::Entry(3),
                LayoutItem::Entry(4),
            ]
        );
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
