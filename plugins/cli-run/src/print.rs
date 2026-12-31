use std::io::{IsTerminal as _, Write as _};

use contract_agent::{LiveEvent, SessionEvent, SessionItem, TurnId};
use contract_llm::Block;

/// The most that is shown of the arguments or the result of a tool, in characters.
const PREVIEW: usize = 160;

/// The model and the files it reads write this text. It must not control the terminal.
fn clean(text: &str) -> String {
    // Some characters change the order of the others, so a command could look like
    // another one.
    let reorders = |c: &char| matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let is_shown = |c: &char| !(c.is_control() || reorders(c)) || matches!(c, '\n' | '\t');
    text.chars().filter(is_shown).collect()
}

/// The start of a text, on one line.
fn preview(text: &str) -> String {
    let mut line: String = text.chars().take(PREVIEW).collect();
    if line.len() < text.len() {
        line.push('…');
    }
    line.replace('\n', " ")
}

// A closed pipe is no reason to stop a turn, so errors of a write are ignored.

pub fn note(text: &str) {
    let _ = writeln!(std::io::stderr(), "{}", clean(text));
}

pub fn error(text: &str) {
    note(&format!("error: {text}"));
}

/// Without the end of the line.
pub fn prompt(text: &str) {
    let mut err = std::io::stderr();
    let _ = err.write_all(text.as_bytes());
    let _ = err.flush();
}

/// Prints one turn.
///
/// What is on stdout cannot be taken back, but a model call that is tried again starts
/// its text again. On a terminal the text is shown as it comes, and the text of the next
/// attempt only from where it goes on. Anything else, like a file, gets the text when
/// the reply is complete.
pub struct Printer {
    turn: TurnId,
    is_live: bool,
    /// Which reply and attempt `text` belongs to.
    place: (u32, u32),
    /// The text of the attempt so far.
    text: String,
    /// The text of the reply that is already on the screen. During a second attempt it
    /// can be longer than `text`.
    shown: String,
    /// The progress of a tool did not end its line.
    in_line: bool,
}

impl Printer {
    pub fn new(turn: TurnId) -> Self {
        Self {
            turn,
            is_live: std::io::stdout().is_terminal(),
            place: (0, 0),
            text: String::new(),
            shown: String::new(),
            in_line: false,
        }
    }

    pub fn item(&mut self, item: SessionItem) {
        match item {
            SessionItem::Durable { event, .. } => self.event(event),
            SessionItem::Snapshot(Some(reply)) if reply.turn == self.turn => {
                self.text((reply.reply, reply.attempt), 0, &reply.text);
            }
            SessionItem::Live(LiveEvent::AssistantDelta {
                turn,
                reply,
                attempt,
                offset,
                text,
                ..
            }) if turn == self.turn => self.text((reply, attempt), offset, &text),
            SessionItem::Live(LiveEvent::ToolProgress { turn, text, .. }) if turn == self.turn => {
                prompt(&clean(&text));
                self.in_line = !text.ends_with('\n');
            }
            _ => {}
        }
    }

    /// Text of the reply at `place`, which starts at `offset` in it.
    fn text(&mut self, place: (u32, u32), offset: u64, text: &str) {
        if place < self.place || !self.is_live {
            return;
        }
        if place > self.place {
            if place.0 > self.place.0 {
                self.shown.clear();
            }
            self.place = place;
            self.text.clear();
        }
        // After a gap in the live events there is a snapshot that starts at 0 again.
        let known = self.text.len().saturating_sub(offset as usize);
        if let Some(new) = text.get(known..) {
            self.text.push_str(new);
            let text = std::mem::take(&mut self.text);
            self.show(&text);
            self.text = text;
        }
    }

    /// Shows what is new in the text of the reply.
    fn show(&mut self, text: &str) {
        // The second attempt is still at a place that the first one had reached.
        if !self.shown.starts_with(text) {
            self.replace(text);
        }
    }

    /// Makes `text` the end of what is on the screen for this reply.
    fn replace(&mut self, text: &str) {
        if !text.starts_with(&self.shown) {
            self.end();
            note("the model call failed and started again");
        }
        let new = text[self.shown.len()..].to_string();
        self.write(&new);
    }

    fn write(&mut self, text: &str) {
        self.shown.push_str(text);
        let mut out = std::io::stdout();
        let _ = out.write_all(clean(text).as_bytes());
        let _ = out.flush();
    }

    /// Ends the line of the text.
    pub fn end(&mut self) {
        if !self.shown.is_empty() && !self.shown.ends_with('\n') {
            self.write("\n");
        }
        self.shown.clear();
    }

    fn event(&mut self, event: SessionEvent) {
        match event {
            SessionEvent::AssistantMessage {
                turn,
                reply,
                content,
                incomplete,
                ..
            } if turn == self.turn => {
                let whole: String = content
                    .iter()
                    .filter_map(|block| match block {
                        Block::Text { text, .. } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                // The live events of this reply can have been missed.
                if reply != self.place.0 {
                    self.shown.clear();
                }
                // An incomplete reply ends where its last attempt did.
                match incomplete {
                    true => self.show(&whole),
                    false => self.replace(&whole),
                }
                self.end();
                self.place = (reply + 1, 0);
                self.text.clear();
                for block in content {
                    if let Block::ToolCall {
                        name, arguments, ..
                    } = block
                    {
                        note(&format!("→ {name} {}", preview(&arguments)));
                    }
                }
            }
            SessionEvent::ToolResult { turn, output, .. } if turn == self.turn => {
                if std::mem::take(&mut self.in_line) {
                    note("");
                }
                let mark = if output.is_error { "✗" } else { "✓" };
                note(&format!("{mark} {}", preview(&output.content)));
            }
            _ => {}
        }
    }
}
