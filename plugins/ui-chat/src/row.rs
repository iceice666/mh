use contract_agent::{Answer, ApprovalId, SessionId};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::text::{TextView, TextViewState};
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};

use crate::transcript::{Entry, Tool, ToolState};

/// What the user did in a row.
pub enum RowEvent {
    Answer(ApprovalId, Answer),
    Show(SessionId),
    /// The row has another height now.
    Resized,
}

/// One entry of the conversation. It is an entity of its own, so that new text draws
/// only this one again.
pub struct Row {
    entry: Entry,
    /// The parsed text of the model.
    markdown: Option<Entity<TextViewState>>,
    /// Shows the output of the tool.
    is_open: bool,
    /// The user has answered this request.
    answered: Option<ApprovalId>,
}

impl EventEmitter<RowEvent> for Row {}

impl Row {
    pub fn new(entry: Entry, cx: &mut Context<Self>) -> Self {
        let mut row = Self {
            entry: Entry::User(String::new()),
            markdown: None,
            is_open: false,
            answered: None,
        };
        row.set(entry, cx);
        row
    }

    pub fn set(&mut self, entry: Entry, cx: &mut Context<Self>) {
        if let Entry::Assistant(text) = &entry {
            match &self.markdown {
                Some(state) => state.update(cx, |state, cx| state.set_text(text, cx)),
                None => {
                    self.markdown = Some(cx.new(|cx| TextViewState::markdown(text, cx)));
                }
            }
        }
        self.entry = entry;
        cx.notify();
    }

    fn tool(&self, tool: &Tool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, border, danger) = (theme.muted_foreground, theme.border, theme.danger);
        let mono = theme.mono_font_family.clone();
        let is_asking = matches!(tool.state, ToolState::Asking(_));
        let state = state(&tool.state);
        let toggle = cx.listener(|row: &mut Self, _, _, cx| {
            row.is_open = !row.is_open;
            cx.emit(RowEvent::Resized);
            cx.notify();
        });
        let head = h_flex()
            .id("head")
            .gap_2()
            .cursor_pointer()
            .on_click(toggle)
            .child(
                div()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child(tool.name.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(muted)
                    .child(tool_line(&tool.arguments)),
            )
            .child(match tool.state {
                ToolState::Failed => div().text_color(danger).child(state),
                _ => div().text_color(muted).child(state),
            });
        let block = |id: &'static str, text: &str| {
            div()
                .id(id)
                .max_h(px(320.))
                .overflow_y_scroll()
                .font_family(mono.clone())
                .text_xs()
                .child(SharedString::from(text.to_string()))
        };
        let mut card = v_flex()
            .gap_2()
            .p_2()
            .border_1()
            .border_color(border)
            .rounded_md()
            .text_sm()
            .child(head);
        // The user has to see the whole call before the decision.
        if self.is_open || is_asking {
            card = card.child(block("arguments", &tool.arguments));
        }
        if self.is_open && !tool.output.is_empty() {
            card = card.child(block("output", &tool.output));
        }
        if let ToolState::Asking(approval) = &tool.state {
            let is_sent = self.answered.as_ref() == Some(approval);
            let answer = |answer: Answer| {
                let approval = approval.clone();
                cx.listener(move |row: &mut Self, _, _, cx| {
                    row.answered = Some(approval.clone());
                    cx.emit(RowEvent::Answer(approval.clone(), answer.clone()));
                    cx.notify();
                })
            };
            let approve = Button::new("approve").label("Approve").primary().small();
            let reject = Button::new("reject").label("Reject").outline().small();
            card = card.child(
                h_flex()
                    .gap_2()
                    .child(approve.disabled(is_sent).on_click(answer(Answer::Approve)))
                    .child(reject.disabled(is_sent).on_click(answer(Answer::Reject))),
            );
        }
        card.into_any_element()
    }
}

/// The arguments on one line. The element cuts the end, but the text is measured before.
fn tool_line(arguments: &str) -> String {
    let words: Vec<&str> = arguments.split_whitespace().collect();
    words.join(" ").chars().take(300).collect()
}

/// What a screen reader says.
fn label(entry: &Entry) -> (Role, String) {
    match entry {
        Entry::User(text) => (Role::Article, format!("You: {text}")),
        Entry::Assistant(text) => (Role::Article, format!("Answer: {text}")),
        Entry::Tool(tool) => {
            let state = state(&tool.state);
            // The arguments only when there is something to decide.
            let arguments = match tool.state {
                ToolState::Asking(_) => tool.arguments.as_str(),
                _ => "",
            };
            let label = format!("Tool {}, {state} {arguments}", tool.name);
            (Role::Group, label)
        }
        Entry::Child { agent, .. } => (Role::Group, format!("Session of {agent}")),
        Entry::Note { text, .. } => (Role::Note, text.clone()),
    }
}

fn state(state: &ToolState) -> &'static str {
    match state {
        ToolState::Running => "running",
        ToolState::Asking(_) => "waits for you",
        ToolState::Done => "done",
        ToolState::Failed => "failed",
    }
}

impl Render for Row {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (role, label) = label(&self.entry);
        let row = div().id("row").role(role).aria_label(label);
        let row = row.w_full().px_4();
        match &self.entry {
            Entry::User(text) => row.child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(cx.theme().muted)
                    .child(SharedString::from(text.clone())),
            ),
            Entry::Assistant(_) => row.children(
                self.markdown
                    .as_ref()
                    .map(|s| TextView::new(s).selectable(true)),
            ),
            Entry::Tool(tool) => row.child(self.tool(&tool.clone(), cx)),
            Entry::Child {
                session,
                agent,
                outcome,
            } => {
                let outcome = outcome.as_deref().unwrap_or("running");
                let id = session.clone();
                let show = cx.listener(move |_, _, _, cx| cx.emit(RowEvent::Show(id.clone())));
                let label = format!("Session of {agent}: {outcome}");
                row.child(
                    Button::new("child")
                        .label(label)
                        .outline()
                        .small()
                        .on_click(show),
                )
            }
            Entry::Note { text, is_error } => {
                let color = match is_error {
                    true => cx.theme().danger,
                    false => cx.theme().muted_foreground,
                };
                row.text_sm()
                    .text_color(color)
                    .child(SharedString::from(text.clone()))
            }
        }
    }
}
