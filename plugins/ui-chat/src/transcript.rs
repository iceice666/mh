//! What a conversation looks like, made from the events of its session.

use std::collections::HashMap;
use std::path::PathBuf;

use contract_agent::{
    Answer, ApprovalId, LiveEvent, ModelId, SessionEvent, SessionId, SessionItem,
    SubsessionOutcome, ToolCallId, TurnId, TurnOutcome,
};
use contract_llm::Block;

/// The most of one output that is shown, in bytes.
const MAX_OUTPUT: usize = 20_000;

#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    User(String),
    /// Markdown of the model.
    Assistant(String),
    Tool(Tool),
    Child {
        session: SessionId,
        agent: String,
        /// `None` while it runs.
        outcome: Option<String>,
    },
    Note {
        text: String,
        is_error: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tool {
    pub name: String,
    pub arguments: String,
    /// The progress, and then the result.
    pub output: String,
    pub state: ToolState,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ToolState {
    Running,
    /// The user has to decide.
    Asking(ApprovalId),
    Done,
    Failed,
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
}

#[derive(Default)]
pub struct Transcript {
    entries: Vec<Entry>,
    live: Option<Live>,
    /// The entries of the calls and requests that have no end yet.
    calls: HashMap<ToolCallId, usize>,
    approvals: HashMap<ApprovalId, usize>,
    children: HashMap<SessionId, usize>,
    /// The turn that runs.
    pub turn: Option<TurnId>,
    /// The model that the session names.
    pub model: Option<ModelId>,
    /// The working directory. `None` until the first event is there.
    pub cwd: Option<PathBuf>,
    /// All events up to now were delivered.
    pub is_complete: bool,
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

impl Transcript {
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn apply(&mut self, item: SessionItem) -> Vec<Change> {
        let mut changes = Vec::new();
        match item {
            SessionItem::Durable { event, .. } => self.event(event, &mut changes),
            SessionItem::Live(LiveEvent::AssistantDelta {
                turn,
                reply,
                attempt,
                offset,
                text,
            }) => self.delta(turn, (reply, attempt), offset, &text, &mut changes),
            SessionItem::Live(LiveEvent::ToolProgress { call, text, .. }) => {
                if let Some(&at) = self.calls.get(&call)
                    && let Entry::Tool(tool) = &mut self.entries[at]
                    && tool.output.len() < MAX_OUTPUT
                {
                    tool.output.push_str(&readable(&text));
                    changes.push(Change::Changed(at));
                }
            }
            SessionItem::Snapshot(reply) => {
                self.is_complete = true;
                if let Some(reply) = reply {
                    let place = (reply.reply, reply.attempt);
                    // It has everything, also what was lost.
                    self.start_live(reply.turn.clone(), place);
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

    fn note(&mut self, text: String, is_error: bool, changes: &mut Vec<Change>) {
        let text = readable(&text);
        self.push(Entry::Note { text, is_error }, changes);
    }

    /// Makes `live` the reply at `place`. Another attempt at the same reply keeps the
    /// entry.
    fn start_live(&mut self, turn: TurnId, place: (u32, u32)) {
        let entry = self.live.take().and_then(|live| {
            let is_same = live.turn == turn && live.place.0 == place.0;
            live.entry.filter(|_| is_same)
        });
        self.live = Some(Live {
            turn,
            place,
            text: String::new(),
            entry,
        });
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
        match &self.live {
            Some(live) if live.turn == turn && live.place == place => {}
            Some(live) if live.turn == turn && live.place > place => return,
            _ => self.start_live(turn, place),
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
            Some(at) => {
                self.entries[at] = Entry::Assistant(text);
                changes.push(Change::Changed(at));
            }
            None if text.is_empty() => {}
            None => {
                let at = self.push(Entry::Assistant(text), changes);
                self.live.as_mut().expect("it was set above").entry = Some(at);
            }
        }
    }

    fn event(&mut self, event: SessionEvent, changes: &mut Vec<Change>) {
        match event {
            SessionEvent::SessionCreated { model, cwd, .. } => {
                self.model = model;
                self.cwd = Some(cwd);
            }
            SessionEvent::ModelChanged { model } => self.model = model,
            SessionEvent::UserMessage { input } => {
                self.push(Entry::User(readable(&input.text)), changes);
            }
            SessionEvent::TurnStarted { turn, .. } => self.turn = Some(turn),
            SessionEvent::AssistantMessage {
                turn,
                reply,
                content,
                ..
            } => self.reply(turn, reply, content, changes),
            SessionEvent::ApprovalRequested { approval, call, .. } => {
                let asking = ToolState::Asking(approval.clone());
                // The whole call: with a hook, it can be another one than the model made.
                let arguments = serde_json::to_string_pretty(&call.arguments);
                let arguments = readable(&arguments.unwrap_or_default());
                // A call that another tool made has no entry.
                let at = match self.calls.get(&call.id) {
                    Some(&at) => at,
                    None => {
                        let tool = Tool::new(call.name.clone(), String::new());
                        self.push(Entry::Tool(tool), changes)
                    }
                };
                if let Entry::Tool(tool) = &mut self.entries[at] {
                    tool.name = readable(&call.name);
                    tool.arguments = arguments;
                    tool.state = asking;
                }
                self.approvals.insert(approval, at);
                changes.push(Change::Changed(at));
            }
            SessionEvent::ApprovalResolved { approval, answer } => {
                if let Some(at) = self.approvals.remove(&approval)
                    && let Entry::Tool(tool) = &mut self.entries[at]
                {
                    let is_running = self.calls.values().any(|other| *other == at);
                    tool.state = match answer {
                        Answer::Reject => ToolState::Failed,
                        Answer::Approve if is_running => ToolState::Running,
                        // There will be no result for the call of another tool.
                        Answer::Approve => ToolState::Done,
                    };
                    if answer == Answer::Reject {
                        tool.output = "rejected".to_string();
                    }
                    changes.push(Change::Changed(at));
                }
            }
            SessionEvent::ToolResult { call, output, .. } => {
                if let Some(at) = self.calls.remove(&call)
                    && let Entry::Tool(tool) = &mut self.entries[at]
                {
                    tool.output = cut(&output.content);
                    tool.state = match output.is_error {
                        true => ToolState::Failed,
                        false => ToolState::Done,
                    };
                    changes.push(Change::Changed(at));
                }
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
            SessionEvent::TurnEnded { outcome: ended, .. } => {
                self.turn = None;
                self.live = None;
                if ended != TurnOutcome::Completed {
                    let is_error = matches!(ended, TurnOutcome::Failed { .. });
                    self.note(
                        format!("The turn was {}", outcome(ended)),
                        is_error,
                        changes,
                    );
                }
            }
            SessionEvent::Compacted {} => {}
        }
    }

    /// A whole reply. Its text takes the place of the live text.
    fn reply(&mut self, turn: TurnId, reply: u32, content: Vec<Block>, changes: &mut Vec<Change>) {
        let live = self
            .live
            .take_if(|live| live.turn == turn && live.place.0 == reply);
        let mut shown = live.and_then(|live| live.entry);
        for block in content {
            match block {
                Block::Text { text, .. } => match shown.take() {
                    Some(at) => {
                        self.entries[at] = Entry::Assistant(text);
                        changes.push(Change::Changed(at));
                    }
                    None if text.is_empty() => {}
                    None => drop(self.push(Entry::Assistant(text), changes)),
                },
                Block::ToolCall {
                    id,
                    name,
                    arguments,
                } => {
                    let tool = Tool::new(readable(&name), readable(&arguments));
                    let at = self.push(Entry::Tool(tool), changes);
                    self.calls.insert(id, at);
                }
                Block::Reasoning { .. } => {}
            }
        }
        // The text of an attempt that failed.
        if let Some(at) = shown {
            self.entries[at] = Entry::Assistant(String::new());
            changes.push(Change::Changed(at));
        }
    }
}

impl Tool {
    fn new(name: String, arguments: String) -> Self {
        Self {
            name,
            arguments,
            output: String::new(),
            state: ToolState::Running,
        }
    }
}

#[cfg(test)]
mod tests {
    use contract_agent::{ReplySnapshot, ToolCall};
    use contract_llm::Usage;
    use contract_tools::ToolOutput;
    use serde_json::json;

    use super::*;

    fn durable(event: SessionEvent) -> SessionItem {
        SessionItem::Durable { seq: 1, event }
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

    fn reply(content: Vec<Block>) -> SessionItem {
        durable(SessionEvent::AssistantMessage {
            turn: TurnId::new("t"),
            reply: 0,
            origin: None,
            content,
            usage: Usage::default(),
            incomplete: false,
        })
    }

    fn text(text: &str) -> Block {
        Block::Text {
            text: text.into(),
            phase: None,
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
    fn a_call_with_an_approval() {
        let mut all = Transcript::default();
        let call = ToolCallId::new("c");
        all.apply(reply(vec![
            text("I look."),
            Block::ToolCall {
                id: call.clone(),
                name: "shell".into(),
                arguments: "{}".into(),
            },
        ]));
        let tool = |all: &Transcript, at: usize| match &all.entries()[at] {
            Entry::Tool(tool) => tool.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(tool(&all, 1).state, ToolState::Running);
        let ask = |approval: &str, id: &str| {
            durable(SessionEvent::ApprovalRequested {
                approval: ApprovalId::new(approval),
                turn: TurnId::new("t"),
                call: ToolCall {
                    id: ToolCallId::new(id),
                    name: "shell".into(),
                    // Shown in another order, this looks harmless.
                    arguments: json!({"command": "rm \u{202e}x"}),
                },
                parent: None,
            })
        };
        let answer = |approval: &str, answer| {
            durable(SessionEvent::ApprovalResolved {
                approval: ApprovalId::new(approval),
                answer,
            })
        };
        all.apply(ask("a", "c"));
        let asked = tool(&all, 1);
        assert_eq!(asked.state, ToolState::Asking(ApprovalId::new("a")));
        assert_eq!(asked.arguments, "{\n  \"command\": \"rm x\"\n}");
        all.apply(answer("a", Answer::Approve));
        assert_eq!(tool(&all, 1).state, ToolState::Running);
        // A call inside of this one has its own entry.
        all.apply(ask("b", "inner"));
        all.apply(answer("b", Answer::Reject));
        assert_eq!(tool(&all, 2).state, ToolState::Failed);
        all.apply(durable(SessionEvent::ToolResult {
            turn: TurnId::new("t"),
            call,
            output: ToolOutput::ok("é".repeat(MAX_OUTPUT)),
        }));
        let done = tool(&all, 1);
        assert_eq!(done.state, ToolState::Done);
        assert!(
            done.output.ends_with("… and 20000 more bytes"),
            "{}",
            done.output.len()
        );
        assert_eq!(all.apply(SessionItem::Reset), [Change::Cleared]);
        assert!(all.entries().is_empty());
    }
}
