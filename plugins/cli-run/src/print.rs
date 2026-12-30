use std::io::Write as _;

use contract_agent::{LiveEvent, SessionEvent, SessionItem, TurnId};
use contract_llm::Block;

/// The most that is shown of the arguments or the result of a tool, in characters.
const PREVIEW: usize = 160;

/// The model and the files it reads write this text. It must not control the terminal.
fn clean(text: &str) -> String {
    let is_shown = |c: &char| !c.is_control() || matches!(c, '\n' | '\t');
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

/// Prints one turn.
pub struct Printer {
    turn: TurnId,
    /// Which reply and attempt `shown` belongs to.
    place: (u32, u32),
    /// The text of the reply that is already on the screen.
    shown: String,
}

impl Printer {
    pub fn new(turn: TurnId) -> Self {
        Self {
            turn,
            place: (0, 0),
            shown: String::new(),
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
            }) if turn == self.turn => self.text((reply, attempt), offset, &text),
            SessionItem::Live(LiveEvent::ToolProgress { turn, text, .. }) if turn == self.turn => {
                let _ = write!(std::io::stderr(), "{}", clean(&text));
            }
            _ => {}
        }
    }

    /// Text of the reply at `place`, which starts at `offset` in it.
    fn text(&mut self, place: (u32, u32), offset: u64, text: &str) {
        if place < self.place {
            return;
        }
        if place > self.place {
            if place.0 == self.place.0 {
                self.end();
                note("the model call failed and starts again");
            }
            self.place = place;
            self.shown.clear();
        }
        // After a gap in the live events there is a snapshot that starts at 0 again.
        let known = self.shown.len().saturating_sub(offset as usize);
        if let Some(new) = text.get(known..) {
            self.write(new);
        }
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
                let place = (
                    reply,
                    if reply == self.place.0 {
                        self.place.1
                    } else {
                        0
                    },
                );
                self.text(place, 0, &whole);
                self.end();
                self.place = (reply + 1, 0);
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
                let mark = if output.is_error { "✗" } else { "✓" };
                note(&format!("{mark} {}", preview(&output.content)));
            }
            _ => {}
        }
    }
}
