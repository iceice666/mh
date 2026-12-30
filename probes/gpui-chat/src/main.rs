//! Probe: how long does a frame take in a conversation of 5,000 messages?
//!
//! Each message is its own entity with a markdown state, in the virtual list of
//! gpui-component. No window appears: gpui draws into a texture. The time of a frame is
//! the update, the layout, the paint, and the wait for the GPU.
//!
//!     cargo run --release -- [messages] [picture.png]

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, HeadlessAppContext, IntoElement,
    ParentElement as _, Render, Styled as _, Window, div, px, size,
};
use gpui_component::ActiveTheme as _;
use gpui_component::Root;
use gpui_component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_component::text::{TextView, TextViewState};

const ANSWER: &str = "## Result\n\nThe function `read_file` returns **the whole file**, so the \
caller has to cut it. There are three places to change:\n\n- `src/lib.rs`: the limit\n- \
`src/tool.rs`: the message\n- the test\n\n```rust\nfn main() {\n    let text = read(\"a.txt\");\n    \
println!(\"{text}\");\n}\n```\n\nAfter that, everything works as before.\n";

struct Message {
    is_user: bool,
    text: Entity<TextViewState>,
}

impl Message {
    fn new(is_user: bool, text: &str, cx: &mut Context<Self>) -> Self {
        let text = cx.new(|cx| TextViewState::markdown(text, cx));
        Self { is_user, text }
    }
}

impl Render for Message {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let row = div().w_full().px_4().py_2().child(TextView::new(&self.text));
        if self.is_user { row.bg(cx.theme().muted) } else { row }
    }
}

struct Chat {
    messages: Vec<Entity<Message>>,
    scroller: Entity<MessageScrollerState>,
}

impl Render for Chat {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let row = cx.processor(|chat: &mut Self, index: usize, _, _| -> AnyElement {
            chat.messages[index].clone().into_any_element()
        });
        let row = std::cell::RefCell::new(row);
        div()
            .size_full()
            .bg(cx.theme().background)
            .child(MessageScroller::new("chat", self.scroller.clone(), move |i, window, cx| {
                (row.borrow_mut())(i, window, cx)
            }).size_full())
    }
}

fn report(name: &str, mut times: Vec<Duration>) {
    times.sort();
    let at = |part: f64| times[((times.len() - 1) as f64 * part) as usize].as_secs_f64() * 1e3;
    println!(
        "{name:28} {:4} frames  median {:6.2} ms  p95 {:6.2} ms  max {:6.2} ms",
        times.len(), at(0.5), at(0.95), at(1.0)
    );
}

fn main() {
    let mut args = std::env::args().skip(1);
    let count: usize = args.next().map_or(5000, |n| n.parse().unwrap());
    let picture = args.next();
    let text_system = gpui_platform::current_platform(true).text_system();
    let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(()), || {
        gpui_platform::current_headless_renderer()
    });
    cx.update(gpui_component::init);

    let start = Instant::now();
    let mut chat = None;
    let window = cx
        .open_window(size(px(1200.), px(900.)), |window, cx| {
            let view = cx.new(|cx| Chat {
                messages: (0..count)
                    .map(|i| {
                        let is_user = i % 2 == 0;
                        let text = match is_user {
                            true => format!("Question {i}: what does this file do?"),
                            false => format!("Answer {i}\n\n{ANSWER}"),
                        };
                        cx.new(|cx| Message::new(is_user, &text, cx))
                    })
                    .collect(),
                scroller: cx.new(|cx| MessageScrollerState::new(count, cx)),
            });
            chat = Some(view.clone());
            cx.new(|cx| Root::new(view, window, cx))
        })
        .unwrap();
    let chat = chat.unwrap();
    cx.run_until_parked();
    println!("open with {count} messages: {:?}", start.elapsed());

    let mut frame = |change: &mut dyn FnMut(&mut App)| {
        let start = Instant::now();
        cx.update(|cx| change(cx));
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        let drawn = start.elapsed();
        let image = cx.capture_screenshot(window.into()).unwrap();
        (drawn, start.elapsed(), image)
    };

    for _ in 0..5 {
        frame(&mut |_| {});
    }
    let mut stream = (Vec::new(), Vec::new());
    let words: Vec<&str> = ANSWER.split_inclusive(' ').collect();
    let mut last = None;
    for i in 0..600 {
        let word = words[i % words.len()];
        let (drawn, whole, image) = frame(&mut |cx| {
            chat.update(cx, |chat, cx| {
                let message = chat.messages.last().unwrap().clone();
                message.update(cx, |message, cx| {
                    message.text.update(cx, |text, cx| text.push_str(word, cx));
                    cx.notify();
                });
            })
        });
        stream.0.push(drawn);
        stream.1.push(whole);
        last = Some(image);
    }
    report("streaming, without the GPU", stream.0);
    report("streaming, with the GPU", stream.1);
    if let (Some(path), Some(image)) = (picture, last) {
        image.save(path).unwrap();
    }

    let mut scroll = (Vec::new(), Vec::new());
    for i in 0..600 {
        let (drawn, whole, _) = frame(&mut |cx| {
            chat.update(cx, |chat, cx| {
                chat.scroller.update(cx, |state, cx| {
                    let index = count.saturating_sub(10 + i);
                    state.scroll_to_item(index, cx);
                });
                cx.notify();
            })
        });
        scroll.0.push(drawn);
        scroll.1.push(whole);
    }
    report("one message up, no GPU", scroll.0);
    report("one message up, with GPU", scroll.1);

    let mut jump = Vec::new();
    for i in 0..200 {
        let (drawn, _, _) = frame(&mut |cx| {
            chat.update(cx, |chat, cx| {
                chat.scroller.update(cx, |state, cx| {
                    state.scroll_to_item((i * 7919) % count, cx);
                });
                cx.notify();
            })
        });
        jump.push(drawn);
    }
    report("jumps, without the GPU", jump);
}
