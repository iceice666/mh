//! How long a frame takes in a long conversation, with the rows of this plugin. The
//! limit is in `plans/ui.md`, "GUI 框架：gpui".
//!
//! It needs a GPU, a release build and the main thread, so it is not a test:
//!
//!     cargo run -p ui-chat --release --features measure --example frames

use std::cell::RefCell;
use std::time::{Duration, Instant};

use contract_agent::{
    LiveEvent, RequestKey, SessionEvent, SessionItem, Timestamp, ToolCallId, TurnId, TurnOutcome,
    Usage, UserInput,
};
use contract_llm::{Block, Cost};
use contract_tools::ToolOutput;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    StyleRefinement, Styled as _, Window, div, px, size,
};
use gpui_component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_component::{ActiveTheme as _, Root};
use serde_json::json;

use crate::row::Row;
use crate::transcript::{Change, Entry, LayoutItem, Transcript};

/// The limit for the slowest frame in twenty, in milliseconds.
pub const LIMIT: f64 = 16.0;

const ANSWER: &str = "## Result\n\nThe function `read_file` returns **the whole file**, so the \
caller has to cut it. There are three places to change:\n\n- `src/lib.rs`: the limit\n- \
`src/tool.rs`: the message\n- the test\n\n```rust\nfn main() {\n    let text = read(\"a.txt\");\n    \
println!(\"{text}\");\n}\n```\n\nAfter that, everything works as before.\n";

/// The conversation as `Chat` shows it, without the input.
struct Conversation {
    transcript: Transcript,
    rows: Vec<Entity<Row>>,
    summaries: Vec<Entity<Row>>,
    visible: Vec<LayoutItem>,
    scroller: Entity<MessageScrollerState>,
}

impl Conversation {
    fn apply(&mut self, item: SessionItem, cx: &mut Context<Self>) {
        for change in self.transcript.apply(item) {
            match change {
                Change::Cleared => {}
                Change::New => {
                    let at = self.rows.len();
                    let entry = self.transcript.entries()[at].clone();
                    self.rows.push(cx.new(|cx| Row::new(entry, None, cx)));
                    self.visible.push(LayoutItem::Entry(at));
                    self.scroller.update(cx, |state, cx| state.append(1, cx));
                }
                Change::Changed(at) => {
                    let entry = self.transcript.entries()[at].clone();
                    self.rows[at].update(cx, |row, cx| row.set(entry, cx));
                    let pos = self
                        .visible
                        .iter()
                        .position(|item| *item == LayoutItem::Entry(at));
                    if let Some(pos) = pos {
                        self.scroller
                            .update(cx, |state, cx| state.remeasure_items(pos..pos + 1, cx));
                    }
                }
                Change::Work(group) => {
                    let seconds = self.transcript.works()[group].seconds;
                    if let Some(row) = self.summaries.get(group) {
                        row.update(cx, |row, cx| row.set(Entry::Work(seconds), cx));
                    } else {
                        let row = cx.new(|cx| Row::new(Entry::Work(seconds), None, cx));
                        self.summaries.push(row);
                    }
                    let items = self.transcript.layout(|_| false);
                    let len = items.len();
                    self.visible = items;
                    self.scroller.update(cx, |state, cx| state.reset(len, cx));
                }
            }
        }
    }
}

impl Render for Conversation {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = RefCell::new(
            cx.processor(|all: &mut Self, at: usize, _, _| -> AnyElement {
                let row = match all.visible.get(at) {
                    Some(LayoutItem::Entry(entry)) => all.rows.get(*entry).cloned(),
                    Some(LayoutItem::Work(group)) => all.summaries.get(*group).cloned(),
                    None => None,
                };
                div().children(row).into_any_element()
            }),
        );
        let list = MessageScroller::new("chat", self.scroller.clone(), move |at, window, cx| {
            (rows.borrow_mut())(at, window, cx)
        });
        let none = StyleRefinement::default().px(px(0.)).pb(px(0.));
        let list = list.with_row_style(none);
        div()
            .size_full()
            .bg(cx.theme().background)
            .child(list.size_full())
    }
}

/// The events of one turn with every kind of row: thoughts, calls that look, a change of
/// a file, a command, a text and the end.
fn turn(n: usize, at: &mut u64) -> Vec<SessionItem> {
    let id = TurnId::new(format!("t{n}"));
    let mut next = |event| {
        *at += 1000;
        SessionItem::Durable {
            seq: *at,
            at: Timestamp(*at),
            event,
        }
    };
    let call = |name: &str, part: &str, arguments: serde_json::Value| Block::ToolCall {
        id: ToolCallId::new(format!("{n}-{part}")),
        name: name.into(),
        arguments: arguments.to_string(),
    };
    let result = |part: &str, content: &str| SessionEvent::ToolResult {
        turn: id.clone(),
        call: ToolCallId::new(format!("{n}-{part}")),
        output: ToolOutput::ok(content),
    };
    let usage = Usage {
        input: 12_000,
        output: 300,
        cost: Some(Cost { usd: 0.01 }),
        ..Usage::default()
    };
    let message = |reply, content| SessionEvent::AssistantMessage {
        turn: id.clone(),
        reply,
        origin: None,
        content,
        usage,
        incomplete: false,
    };
    let reasoning = Block::Reasoning {
        data: json!(1),
        summary: "The user wants to know what the file does. I read it first.".into(),
    };
    let edit =
        json!({"path": "src/lib.rs", "old": "let limit = 10;\n", "new": "let limit = 20;\n"});
    vec![
        next(SessionEvent::UserMessage {
            input: UserInput::new(format!("Question {n}: what does this file do?")),
            queued: None,
        }),
        next(SessionEvent::TurnStarted {
            turn: id.clone(),
            key: RequestKey(format!("k{n}")),
        }),
        next(message(
            0,
            vec![
                reasoning,
                call("read_file", "a", json!({"path": "src/lib.rs"})),
                call("read_file", "b", json!({"path": "src/tool.rs"})),
            ],
        )),
        next(result("a", "fn main() {}\n")),
        next(result("b", "fn tool() {}\n")),
        next(message(
            1,
            vec![
                call("edit_file", "c", edit),
                call("shell", "d", json!({"command": "cargo test"})),
            ],
        )),
        next(result("c", "ok")),
        next(result("d", "test result: ok. 12 passed\n")),
        next(message(
            2,
            vec![Block::Text {
                text: format!("Answer {n}\n\n{ANSWER}"),
                phase: None,
            }],
        )),
        next(SessionEvent::TurnEnded {
            turn: id.clone(),
            outcome: TurnOutcome::Completed,
            usage,
        }),
    ]
}

/// The slowest of twenty frames, in milliseconds.
fn report(name: &str, mut times: Vec<Duration>) -> f64 {
    times.sort();
    let at = |part: f64| times[((times.len() - 1) as f64 * part) as usize].as_secs_f64() * 1e3;
    println!(
        "{name:30} {:4} frames  median {:6.2} ms  p95 {:6.2} ms  max {:6.2} ms",
        times.len(),
        at(0.5),
        at(0.95),
        at(1.0)
    );
    at(0.95)
}

/// Draws a conversation of 5,000 rows, and returns the slowest of twenty frames for a
/// reply that comes and for scrolling, in milliseconds. It must run on the main thread.
pub fn measure() -> (f64, f64) {
    const MESSAGES: usize = 5000;
    let mut cx = ui_native_api::testing::drawing_app();

    let start = Instant::now();
    let mut view = None;
    let window = cx
        .open_window(size(px(1200.), px(900.)), |window, cx| {
            let conversation = cx.new(|cx| {
                let mut all = Conversation {
                    transcript: Transcript::default(),
                    rows: Vec::new(),
                    summaries: Vec::new(),
                    visible: Vec::new(),
                    scroller: cx.new(|cx| MessageScrollerState::new(0, cx)),
                };
                let (mut n, mut at) = (0, 0);
                while all.rows.len() < MESSAGES {
                    for item in turn(n, &mut at) {
                        all.apply(item, cx);
                    }
                    n += 1;
                }
                all
            });
            view = Some(conversation.clone());
            cx.new(|cx| Root::new(conversation, window, cx))
        })
        .unwrap();
    let view = view.unwrap();
    cx.run_until_parked();
    let rows = cx.update(|cx| view.read(cx).visible.len());
    println!("open with {rows} rows: {:?}", start.elapsed());

    let mut frame = |change: &mut dyn FnMut(&mut App)| {
        let start = Instant::now();
        cx.update(|cx| change(cx));
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        // The frame is done when the GPU has drawn it.
        cx.capture_screenshot(window.into()).unwrap();
        start.elapsed()
    };
    for _ in 0..5 {
        frame(&mut |_| {});
    }

    // A reply that comes word by word, at the end of the conversation.
    let live = TurnId::new("live");
    let words: Vec<&str> = ANSWER.split_inclusive(' ').collect();
    let mut offset = 0;
    let mut streaming = Vec::new();
    for i in 0..600 {
        let word = words[i % words.len()];
        let delta = SessionItem::Live(LiveEvent::AssistantDelta {
            turn: live.clone(),
            reply: 0,
            attempt: 0,
            offset,
            text: word.to_string(),
            phase: None,
        });
        offset += word.len() as u64;
        let mut delta = Some(delta);
        streaming.push(frame(&mut |cx| {
            view.update(cx, |all, cx| {
                all.apply(delta.take().expect("one frame"), cx);
                cx.notify();
            });
        }));
    }
    let streaming = report("a reply that comes", streaming);

    let mut scrolling = Vec::new();
    for i in 0..600 {
        scrolling.push(frame(&mut |cx| {
            view.update(cx, |all, cx| {
                let to = rows.saturating_sub(10 + i);
                all.scroller
                    .update(cx, |state, cx| state.scroll_to_item(to, cx));
                cx.notify();
            });
        }));
    }
    let scrolling = report("one row up", scrolling);
    (streaming, scrolling)
}
