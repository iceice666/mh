//! One entry of the conversation, as the user sees it.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use contract_agent::{
    Answer, ApprovalId, Question, QuestionId, Remember, Reply, Rule, RuleScope, Seq, SessionId,
    TurnId,
};
use contract_llm::SearchStatus;
use contract_workspace::SnapshotId;
use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Div, Entity, EventEmitter,
    FocusHandle, FontWeight, ImageCacheError, ImageSource, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Render, RenderImage, Role, SharedString, SharedUri, Stateful,
    StatefulInteractiveElement as _, StyleRefinement, Styled as _, Subscription, Task, Window, div,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::text::{TextView, TextViewState};
use gpui_component::{ActiveTheme as _, Disableable as _, h_flex, v_flex};
use ui_native_api::look::{
    Busy, IconName, button, card, colors, counts, field, headline, icon, icon_button, radio,
    small_button, tick, u,
};

use crate::transcript::{
    self, Entry, Footer, Kind, Sign, StepState, Tool, ToolState, WorkSummary, clock, diff_lines,
    duration, last_lines, looked_title, thought_title, tokens, took,
};

/// The most lines of a change that a row shows.
const MAX_DIFF: usize = 400;
/// How many lines of its output a command shows while it runs, and after it failed.
const TAIL: usize = 8;

/// What the user did in a row.
pub enum RowEvent {
    Answer(ApprovalId, Answer),
    Show(SessionId),
    /// What the user says to a question of the agent.
    Reply(QuestionId, Reply),
    /// The user wants another conversation that starts like this one, up to the end
    /// of the turn with this number.
    Fork(Seq),
    /// The user wants to know which files would go back to before this turn.
    AskRestore(TurnId),
    /// The user has seen them, and wants it.
    Restore(TurnId),
    /// The user wants the files as they were before the restore.
    UndoRestore(SnapshotId),
    /// The user wants to see what the turn changed.
    Review,
    /// The user wants to see a background command in the Tasks panel.
    Job(String),
    /// The user opened or closed the work of a finished turn.
    WorkToggled,
    /// A Markdown image is visible for the first time.
    Image(SharedUri),
    /// The row has another height now.
    Resized,
}

/// The files that a turn changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Changed {
    pub files: usize,
    pub added: usize,
    pub removed: usize,
}

type LoadedImage = Result<Arc<RenderImage>, ImageCacheError>;

/// One entry of the conversation. It is an entity of its own, so that new text draws
/// only this one again.
pub struct Row {
    entry: Entry,
    /// What a screen reader says. It is made once: it can compare two files.
    label: (Role, SharedString),
    /// Where the commands of the session run, for a request.
    place: Option<SharedString>,
    /// The parsed text of the model.
    markdown: Option<Entity<TextViewState>>,
    /// Shared by measurement and painting, including during streaming. None while loading.
    images: HashMap<SharedUri, Option<LoadedImage>>,
    /// The lines of the change that the call makes.
    diff: Vec<(Sign, SharedString)>,
    /// Shows what a short row leaves out. `None` until the user has decided.
    is_open: Option<bool>,
    /// The user has answered this request.
    answered: Option<ApprovalId>,
    /// What the model should do in place of a call that the user rejects.
    note: Option<(Entity<InputState>, Subscription)>,
    /// Gets the keys of a request: Enter allows it once, and Escape rejects it.
    focus: FocusHandle,
    /// The files that the turn changed, for the row at its end.
    changed: Option<Changed>,
    /// How far the user is with putting the files back to before this turn.
    restore: Restore,
    /// The options of a question that the user has chosen, when it takes several.
    chosen: Vec<usize>,
    /// The question whose reply is on its way.
    replied: Option<QuestionId>,
    /// The request should get the keys with the next frame.
    wants_keys: bool,
    /// Draws the row each second, while it shows how long a call runs.
    clock: Option<Task<()>>,
}

impl EventEmitter<RowEvent> for Row {}

/// How far the user is with putting the files back to before a turn.
enum Restore {
    No,
    /// The files that would change. The user has to say yes.
    Asked(Vec<String>),
    /// It is done, and this is how to take it back.
    Done(SnapshotId),
}

/// The question that waits for the user in this entry.
fn asked(entry: &Entry) -> Option<(&QuestionId, &Question)> {
    match entry {
        Entry::Asked {
            question,
            ask,
            reply: None,
            ..
        } => Some((question, ask)),
        _ => None,
    }
}

pub fn is_asking(entry: &Entry) -> Option<&ApprovalId> {
    match entry {
        Entry::Tool(Tool {
            state: ToolState::Asking { approval, .. },
            ..
        }) => Some(approval),
        _ => None,
    }
}

/// Text in the fixed font.
fn code(cx: &App) -> Div {
    div()
        .font_family(cx.theme().mono_font_family.clone())
        .text_size(u(12.))
}

fn search_label(status: SearchStatus, query: Option<&str>) -> String {
    let label = match status {
        SearchStatus::Starting => "Starting web search…",
        SearchStatus::Searching => "Searching the web…",
        SearchStatus::Completed => "Searched the web",
        SearchStatus::Failed => "Web search failed",
    };
    match query {
        Some(q) => format!("{label} · {q}"),
        None => label.to_owned(),
    }
}

/// Each tool or thought puts its icon on the line that joins the steps of the work.
fn marker(content: impl IntoElement, cx: &App) -> Div {
    h_flex()
        .flex_none()
        .w(u(14.))
        .h(u(20.))
        .justify_center()
        .bg(colors(cx).ground)
        .child(content)
}

fn tool_head() -> Div {
    h_flex().w_full().min_w_0().min_h(u(26.)).gap(u(8.))
}

/// A tool has one line on the timeline, with room below it for the details.
fn activity() -> Div {
    v_flex().w_full().min_w_0().gap(u(3.))
}

/// Whether the call runs, or how it ended.
fn sign(state: &ToolState, cx: &App) -> AnyElement {
    let c = colors(cx);
    match state {
        ToolState::Done => icon(IconName::Check, 13.)
            .text_color(c.green)
            .into_any_element(),
        ToolState::Failed => icon(IconName::X, 13.).text_color(c.red).into_any_element(),
        _ => Busy::new("busy", 12.).into_any_element(),
    }
}

/// The name of a tool, or what it did, in a card.
fn name(text: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .font_weight(FontWeight::MEDIUM)
        .child(text.into())
}

/// The small text at the end of the first line of a card.
fn end(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .flex_none()
        .text_size(u(12.))
        .text_color(colors(cx).second)
        .child(text.into())
}

/// A block of code or of output in a card. It scrolls when it is long.
fn block(id: &'static str, text: &str, cx: &App) -> Stateful<Div> {
    code(cx)
        .id(id)
        .w_full()
        .max_h(u(340.))
        .overflow_y_scroll()
        .px(u(12.))
        .py(u(8.))
        .line_height(u(18.))
        .child(SharedString::from(text.to_string()))
}

/// The box around what a request wants to do.
fn inner_box(cx: &App) -> Div {
    let c = colors(cx);
    v_flex().w_full().min_w_0().rounded(u(6.)).bg(c.ground)
}

impl Row {
    pub fn new(entry: Entry, place: Option<SharedString>, cx: &mut Context<Self>) -> Self {
        let mut row = Self {
            entry: Entry::Gone,
            label: (Role::Note, SharedString::default()),
            place,
            markdown: None,
            images: HashMap::new(),
            diff: Vec::new(),
            is_open: None,
            answered: None,
            note: None,
            focus: cx.focus_handle(),
            changed: None,
            restore: Restore::No,
            chosen: Vec::new(),
            replied: None,
            wants_keys: false,
            clock: None,
        };
        row.set(entry, cx);
        row
    }

    pub fn set_place(&mut self, place: Option<SharedString>, cx: &mut Context<Self>) {
        self.place = place;
        cx.notify();
    }

    /// The files that would change, for the user to see before they do.
    pub fn ask_restore(&mut self, files: Vec<String>, cx: &mut Context<Self>) {
        self.restore = Restore::Asked(files);
        cx.emit(RowEvent::Resized);
        cx.notify();
    }

    /// The files went back, or the user took that back (`None`).
    pub fn restored(&mut self, saved: Option<SnapshotId>, cx: &mut Context<Self>) {
        self.restore = saved.map_or(Restore::No, Restore::Done);
        cx.emit(RowEvent::Resized);
        cx.notify();
    }

    /// What the turn changed.
    pub fn set_changed(&mut self, changed: Changed, cx: &mut Context<Self>) {
        self.changed = Some(changed);
        cx.emit(RowEvent::Resized);
        cx.notify();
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
        if let Entry::Asked { is_plan: true, .. } = &entry {
            let plan = plan_text(&entry);
            self.markdown = Some(cx.new(|cx| TextViewState::markdown(&plan, cx)));
        }
        if is_asking(&entry).is_none() && asked(&entry).is_none() {
            self.note = None;
        }
        let is_running = match &entry {
            Entry::Tool(tool) => {
                self.diff.clear();
                if let Some((old, new)) = tool.change() {
                    let lines = diff_lines(&old, &new).into_iter();
                    self.diff = lines.map(|(sign, text)| (sign, text.into())).collect();
                }
                tool.state == ToolState::Running
            }
            _ => false,
        };
        self.clock = match (is_running, self.clock.take()) {
            (false, _) => None,
            (true, Some(clock)) => Some(clock),
            (true, None) => Some(cx.spawn(async move |row, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if row.update(cx, |_, cx| cx.notify()).is_err() {
                        return;
                    }
                }
            })),
        };
        let (role, text) = label(&entry);
        self.label = (role, text.into());
        self.entry = entry;
        cx.notify();
    }

    /// Whether the row waits for an answer of the user.
    pub fn asks(&self) -> bool {
        is_asking(&self.entry).is_some_and(|approval| self.answered.as_ref() != Some(approval))
    }

    fn reply(&mut self, question: QuestionId, reply: Reply, cx: &mut Context<Self>) {
        self.replied = Some(question.clone());
        cx.emit(RowEvent::Reply(question, reply));
        cx.notify();
    }

    /// Lets the request take the keys, so that Enter and Escape answer it.
    pub fn take_keys(&mut self, cx: &mut Context<Self>) {
        self.wants_keys = true;
        cx.notify();
    }

    /// Whether the row shows everything. `at_first` is what it does until the user
    /// clicks on it.
    fn shows_all(&self, at_first: bool) -> bool {
        self.is_open.unwrap_or(at_first)
    }

    /// Opens or closes the row, which is `is_open` now.
    fn toggle(
        &self,
        is_open: bool,
        cx: &Context<Self>,
    ) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static + use<> {
        let row = cx.weak_entity();
        move |_, _, cx| {
            let _ = row.update(cx, |row, cx| {
                row.is_open = Some(!is_open);
                cx.emit(RowEvent::Resized);
                cx.notify();
            });
        }
    }

    /// Whether the work of a finished turn is open.
    pub fn is_open(&self) -> bool {
        self.shows_all(false)
    }

    /// Opens or closes the work of a finished turn, without going through the user.
    pub fn set_open(&mut self, is_open: bool, cx: &mut Context<Self>) {
        if self.is_open != Some(is_open) {
            self.is_open = Some(is_open);
            cx.notify();
        }
    }

    /// Opens or closes the work of a finished turn. The conversation shows or hides
    /// the rows of the work.
    fn toggle_work(
        &self,
        is_open: bool,
        cx: &Context<Self>,
    ) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static + use<> {
        let row = cx.weak_entity();
        move |_, _, cx| {
            let _ = row.update(cx, |row, cx| {
                row.is_open = Some(!is_open);
                cx.emit(RowEvent::WorkToggled);
                cx.notify();
            });
        }
    }

    fn answer(&mut self, approval: ApprovalId, answer: Answer, cx: &mut Context<Self>) {
        self.answered = Some(approval.clone());
        cx.emit(RowEvent::Answer(approval, answer));
        cx.notify();
    }

    /// The field for words of the user: an answer to a question, or what the model should
    /// do in place of a call.
    fn words(
        &mut self,
        hint: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some((input, _)) = &self.note {
            return input.clone();
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
        let on_input = cx.subscribe(&input, |row: &mut Self, _, event: &InputEvent, cx| {
            match event {
                InputEvent::PressEnter { .. } => row.send_words(cx),
                // The button that sends the words waits for the first one.
                InputEvent::Change => cx.notify(),
                _ => {}
            }
        });
        self.note = Some((input.clone(), on_input));
        input
    }

    fn typed(&self, cx: &App) -> Option<String> {
        let (input, _) = self.note.as_ref()?;
        let text = input.read(cx).value().trim().to_string();
        Some(text).filter(|text| !text.is_empty())
    }

    /// Enter in the field for words.
    fn send_words(&mut self, cx: &mut Context<Self>) {
        let words = self.typed(cx);
        if let Some(approval) = is_asking(&self.entry).cloned() {
            self.answer(approval, Answer::Reject { note: words }, cx);
        } else if let Some((question, _)) = asked(&self.entry)
            && let Some(words) = words
        {
            self.reply(question.clone(), Reply::Text(words), cx);
        }
    }

    /// A question of the agent: the options, a field for other words, and a way out.
    fn question(
        &mut self,
        question: &QuestionId,
        ask: &Question,
        reply: Option<&Reply>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = colors(cx);
        let text = div()
            .font_weight(FontWeight::SEMIBOLD)
            .child(SharedString::from(ask.text.clone()));
        // The reply is there, or on its way: nothing is left to choose.
        if let Some(reply) = reply {
            return activity()
                .px(u(12.))
                .py(u(10.))
                .gap(u(2.))
                .child(text)
                .child(div().text_color(c.second).child(said(ask, reply)))
                .into_any_element();
        }
        let is_sent = self.replied.as_ref() == Some(question);
        let mut options = Vec::new();
        for (at, option) in ask.options.iter().enumerate() {
            let is_chosen = self.chosen.contains(&at);
            let id = question.clone();
            let multiple = ask.multiple;
            let choose = cx.listener(move |row: &mut Self, _, _, cx| match multiple {
                true => {
                    match row.chosen.iter().position(|chosen| *chosen == at) {
                        Some(place) => drop(row.chosen.remove(place)),
                        None => row.chosen.push(at),
                    }
                    cx.notify();
                }
                false => row.reply(id.clone(), Reply::Options(vec![at]), cx),
            });
            let about = option.description.clone().map(|about| {
                div()
                    .text_size(u(12.))
                    .text_color(c.second)
                    .child(SharedString::from(about))
            });
            // One choice is an answer. For several there is a box to tick.
            let sign = match multiple {
                true => tick(is_chosen, cx),
                false => radio(is_chosen, cx),
            };
            let content = h_flex()
                .w_full()
                .min_w_0()
                .items_start()
                .gap(u(8.))
                .text_size(u(13.))
                .text_left()
                .whitespace_normal()
                .child(sign.mt(u(3.)))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .child(option.label.clone()),
                        )
                        .children(about),
                );
            options.push(
                Button::new(("option", at))
                    .w_full()
                    .h_auto()
                    .px(u(10.))
                    .py(u(7.))
                    .line_height(u(19.5))
                    .bg(c.ground)
                    .border_color(if is_chosen { c.text } else { c.edge })
                    .accessibility_label(option.label.clone())
                    .disabled(is_sent)
                    .child(content)
                    .on_click(choose),
            );
        }
        let hint = match ask.options.is_empty() {
            true => "Write your answer",
            false => "Another answer",
        };
        let own = self.words(hint, window, cx);
        let words = self.typed(cx);
        // The choice, or the words of the user.
        let (label, reply) = match (ask.multiple && !self.chosen.is_empty(), words) {
            (true, _) => {
                let mut chosen = self.chosen.clone();
                chosen.sort_unstable();
                ("Send the choice", Some(Reply::Options(chosen)))
            }
            (false, words) => ("Send the answer", words.map(Reply::Text)),
        };
        let is_off = is_sent || reply.is_none();
        let id = question.clone();
        let send = cx.listener(move |row: &mut Self, _, _, cx| {
            if let Some(reply) = reply.clone() {
                row.reply(id.clone(), reply, cx);
            }
        });
        let id = question.clone();
        let skip = cx.listener(move |row: &mut Self, _, _, cx| {
            row.reply(id.clone(), Reply::Skipped, cx);
        });
        let buttons = h_flex()
            .flex_wrap()
            .gap(u(8.))
            .child(
                button("choose", "Answer")
                    .primary()
                    .h(u(30.))
                    .accessibility_label(label)
                    .disabled(is_off)
                    .on_click(send),
            )
            .child(
                button("skip", "Let the agent decide")
                    .h(u(30.))
                    .accessibility_label("Skip the question")
                    .disabled(is_sent)
                    .on_click(skip),
            );
        activity()
            .rounded(u(10.))
            .p(u(14.))
            .gap(u(8.))
            .bg(c.blue_ground)
            .child(text)
            .children(options)
            .child(field(&own, 32.).bg(c.ground).aria_label("Your answer"))
            .child(buttons)
            .into_any_element()
    }

    /// The first layout requests the file. Further layouts and animation frames
    /// reuse it until this row leaves the conversation.
    fn image(&mut self, uri: &SharedUri, cx: &mut Context<Self>) -> Option<LoadedImage> {
        if let Some(image) = self.images.get(uri) {
            return image.clone();
        }
        self.images.insert(uri.clone(), None);
        cx.emit(RowEvent::Image(uri.clone()));
        None
    }

    fn markdown(&self, size: f32, cx: &Context<Self>) -> Option<TextView> {
        let row = cx.weak_entity();
        let text = TextView::new(self.markdown.as_ref()?)
            .selectable(true)
            .text_size(u(size))
            .inline_code_style(inline_code(cx))
            .image_source(move |uri| {
                // Only inline data belongs to the document itself. Never let GPUI
                // fetch a model-provided URL or open a file on the client.
                if uri
                    .split_once(':')
                    .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("data"))
                {
                    return uri.clone().into();
                }
                let (row, uri) = (row.clone(), uri.clone());
                ImageSource::from(move |_: &mut Window, cx: &mut App| {
                    row.upgrade()?.update(cx, |row, cx| row.image(&uri, cx))
                })
            });
        Some(text)
    }

    pub fn set_image(&mut self, uri: SharedUri, image: LoadedImage, cx: &mut Context<Self>) {
        self.images.insert(uri, Some(image));
        cx.emit(RowEvent::Resized);
        cx.notify();
    }

    /// A plan that the agent wants to follow, and what the user says to it.
    fn proposal(
        &mut self,
        question: &QuestionId,
        ask: &Question,
        reply: Option<&Reply>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = colors(cx);
        let title = match reply {
            None => "The plan is ready",
            Some(_) => "The plan",
        };
        let head = h_flex()
            .w_full()
            .gap(u(8.))
            .child(icon(IconName::ListChecks, 14.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            );
        let plan = self.markdown(13., cx);
        if let Some(reply) = reply {
            return activity()
                .p(u(12.))
                .gap(u(8.))
                .child(head)
                .children(plan)
                .child(div().text_color(c.second).child(said(ask, reply)))
                .into_any_element();
        }
        let is_sent = self.replied.as_ref() == Some(question);
        let buttons = ask.options.iter().enumerate().map(|(at, option)| {
            let id = question.clone();
            let choose = cx.listener(move |row: &mut Self, _, _, cx| {
                row.reply(id.clone(), Reply::Options(vec![at]), cx);
            });
            let button = button(("option", at), option.label.clone()).h(u(30.));
            // The first one goes on in the way that asks the most.
            let button = if at == 0 { button.primary() } else { button };
            button.disabled(is_sent).on_click(choose)
        });
        let buttons: Vec<_> = buttons.collect();
        let own = self.words("Or say what to change", window, cx);
        let about = "Plan mode \u{b7} nothing was changed";
        activity()
            .rounded(u(10.))
            .p(u(14.))
            .gap(u(10.))
            .bg(c.blue_ground)
            .child(head.child(end(about, cx).text_color(c.blue_text)))
            .children(plan)
            .child(h_flex().flex_wrap().gap(u(8.)).children(buttons))
            .child(field(&own, 30.).bg(c.ground).aria_label("Your answer"))
            .into_any_element()
    }

    /// The lines that a change removes and adds.
    fn diff(&self, cx: &App) -> Stateful<Div> {
        let c = colors(cx);
        let more = self.diff.len().saturating_sub(MAX_DIFF);
        let shown = self.diff.iter().take(MAX_DIFF).map(|(sign, text)| {
            let line = h_flex()
                .w_full()
                .items_start()
                .px(u(12.))
                .line_height(u(20.));
            let (mark, line) = match sign {
                Sign::Same => ("", line),
                Sign::Added => ("+", line.bg(c.added)),
                Sign::Removed => ("\u{2212}", line.bg(c.removed)),
            };
            // An empty line is as high as the others.
            let text = match text.is_empty() {
                true => SharedString::from(" "),
                false => text.clone(),
            };
            line.child(div().flex_none().w(u(16.)).child(mark))
                .child(div().flex_1().min_w_0().child(text))
        });
        let rest = (more > 0).then(|| {
            let line = div().px(u(12.)).py(u(4.)).text_color(c.muted);
            line.child(format!("\u{2026} and {more} more lines"))
        });
        code(cx)
            .id("diff")
            .w_full()
            .max_h(u(360.))
            .overflow_y_scroll()
            .children(shown)
            .children(rest)
    }

    /// What a call wants to do, in the form that fits its tool.
    fn wish(&self, tool: &Tool, cx: &App) -> AnyElement {
        let c = colors(cx);
        let inner = inner_box(cx);
        if tool.name == "plugin_load" {
            let name = tool.text("name").unwrap_or_default();
            let language = tool.text("language").unwrap_or_else(|| "ts".into());
            let script = tool.text("code").unwrap_or_default();
            let requested = tool
                .input
                .get("permissions")
                .map(|v| v.to_string())
                .unwrap_or_else(|| "none".into());
            let permissions = format!("Requested permissions: {requested}");
            return inner
                .child(block("permissions", &permissions, cx))
                .child(block("entry", &format!("{name}/index.{language}"), cx))
                .child(block("code", &script, cx))
                .into_any_element();
        }
        match tool.kind() {
            Kind::Edit if !self.diff.is_empty() => {
                let path = code(cx)
                    .w_full()
                    .px(u(10.))
                    .py(u(3.))
                    .rounded_t(u(5.))
                    .bg(c.panel)
                    .border_b_1()
                    .border_color(c.line)
                    .text_color(c.soft)
                    .child(tool.text("path").unwrap_or_default());
                inner.child(path).child(self.diff(cx)).into_any_element()
            }
            Kind::Shell => {
                let command = tool.text("command").unwrap_or_default();
                let inner = inner.child(block("command", &command, cx));
                let inner = if tool.name == "shell_start" {
                    let timeout = tool
                        .input
                        .get("timeout")
                        .and_then(|value| value.as_u64())
                        .unwrap_or(30 * 60);
                    inner.child(
                        div()
                            .px(u(12.))
                            .pb(u(6.))
                            .text_size(u(12.))
                            .text_color(c.second)
                            .child(format!(
                                "Runs in the background. It stops after at most {timeout} seconds if it has not ended."
                            )),
                    )
                } else {
                    inner
                };
                inner.into_any_element()
            }
            Kind::Script => {
                let script = tool.text("code").unwrap_or_default();
                inner.child(block("code", &script, cx)).into_any_element()
            }
            _ => inner
                .child(block("arguments", &tool.arguments, cx))
                .into_any_element(),
        }
    }

    /// The button that also keeps a rule. The arrow next to it says for how long.
    fn always(
        &self,
        at: usize,
        rule: &Rule,
        approval: &ApprovalId,
        is_sent: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = colors(cx);
        let (what, label) = match &rule.prefix {
            Some(prefix) => (prefix.clone(), format!("Always allow `{prefix}`")),
            None => (rule.tool.clone(), format!("Always allow {}", rule.tool)),
        };
        let keep = |scope: RuleScope| Answer::Approve {
            remember: Some(Remember {
                rule: rule.clone(),
                scope,
            }),
        };
        let text = h_flex()
            .gap(u(5.))
            .text_size(u(13.))
            .child("Always allow")
            .child(code(cx).max_w(u(220.)).truncate().child(what));
        let (id, answer) = (approval.clone(), keep(RuleScope::Session));
        let once = cx.listener(move |row: &mut Self, _, _, cx| {
            row.answer(id.clone(), answer.clone(), cx);
        });
        let allow = Button::new(("always", at))
            .h(u(30.))
            .px(u(12.))
            .bg(c.ground)
            .border_color(c.edge)
            .rounded_r(u(0.))
            .accessibility_label(label.clone())
            .tooltip("As long as this session lasts")
            .disabled(is_sent)
            .child(text)
            .on_click(once);
        let (row, id) = (cx.weak_entity(), approval.clone());
        let scopes = [
            ("this session", keep(RuleScope::Session)),
            ("this directory", keep(RuleScope::Directory)),
        ];
        let more = Button::new(("scope", at))
            .h(u(30.))
            .px(u(5.))
            .bg(c.ground)
            .border_color(c.edge)
            .border_l(gpui::px(0.))
            .rounded_l(u(0.))
            .accessibility_label(format!("{label} for"))
            .disabled(is_sent)
            .child(icon(IconName::ChevronDown, 12.).text_color(c.muted))
            .dropdown_menu(move |mut menu, _, _| {
                menu = menu.label("Always allow it in");
                for (name, answer) in &scopes {
                    let (row, id, answer) = (row.clone(), id.clone(), answer.clone());
                    menu = menu.item(PopupMenuItem::new(*name).on_click(move |_, _, cx| {
                        let (id, answer) = (id.clone(), answer.clone());
                        let _ = row.update(cx, |row, cx| row.answer(id, answer, cx));
                    }));
                }
                menu
            });
        h_flex()
            .flex_none()
            .child(allow)
            .child(more)
            .into_any_element()
    }

    /// The question about a call, and the ways to answer it.
    fn request(
        &mut self,
        tool: &Tool,
        approval: &ApprovalId,
        offers: &[Rule],
        from: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = colors(cx);
        let (question, about) = match (tool.kind(), tool.name.as_str()) {
            (Kind::Shell, "shell_start") => {
                ("Run this command in the background?", IconName::Terminal)
            }
            (Kind::Shell, _) => ("Run this command?", IconName::Terminal),
            (Kind::Edit, "write_file") => ("Write this file?", IconName::Pencil),
            (Kind::Edit, _) => ("Edit this file?", IconName::Pencil),
            (Kind::Script, _) => ("Run this script?", IconName::Braces),
            (_, "plugin_load") => ("Run this temporary plugin?", IconName::Braces),
            (_, "plugin_save") => ("Install this trusted plugin?", IconName::Braces),
            (_, "plugin_unload") => ("Unload this temporary plugin?", IconName::Braces),
            _ => ("Allow this call?", IconName::Wrench),
        };
        // Which tool asks, and where a command would run.
        let whose = match (from, &self.place, tool.kind()) {
            (Some(from), _, _) => format!("{from} \u{203a} {}", tool.name),
            (None, Some(place), Kind::Shell) => format!("{} \u{b7} in {place}", tool.name),
            _ => tool.name.clone(),
        };
        let head = h_flex()
            .w_full()
            .gap(u(8.))
            .child(icon(about, 14.))
            .child(
                div()
                    .flex_none()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(question),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_right()
                    .text_size(u(12.))
                    .text_color(c.amber_text)
                    .child(whose),
            );
        let from = from.map(|from| {
            let text = match from {
                "run_script" => "A script that the agent wrote asks for this.".to_string(),
                from => format!("The tool {from} asks for this."),
            };
            div().text_size(u(12.)).text_color(c.second).child(text)
        });

        let warning = match tool.name.as_str() {
            "plugin_load" => Some(
                "Runs across sessions and replaces any draft of the same name. Check requested access to events, tools, network and authenticated requests.",
            ),
            "plugin_save" => Some(
                "This plugin will start automatically. Saving does not grant additional permissions.",
            ),
            "plugin_unload" => {
                Some("This removes the plugin from all sessions and discards its unsaved state.")
            }
            _ => None,
        };
        let is_sent = self.answered.as_ref() == Some(approval);
        let has_keys = self.wants_keys || self.focus.is_focused(window);
        let answer = |answer: Answer| {
            let approval = approval.clone();
            cx.listener(move |row: &mut Self, _, _, cx| {
                row.answer(approval.clone(), answer.clone(), cx);
            })
        };
        // The keys work only while the request has them.
        let with_key = |text: &'static str, key: &'static str, color| {
            let key = has_keys.then(|| div().text_size(u(11.)).text_color(color).child(key));
            let line = h_flex().gap(u(7.)).text_size(u(13.));
            line.child(text).children(key)
        };
        let once = Button::new("approve")
            .primary()
            .h(u(30.))
            .px(u(12.))
            .font_weight(FontWeight::MEDIUM)
            .accessibility_label("Approve")
            .disabled(is_sent)
            .child(with_key("Allow once", "\u{23ce}", c.edge))
            .on_click(answer(Answer::approve()));
        let deny = Button::new("reject")
            .h(u(30.))
            .px(u(12.))
            .bg(c.ground)
            .border_color(c.edge)
            .accessibility_label("Reject")
            .disabled(is_sent)
            .child(with_key("Deny", "esc", c.muted))
            .on_click(answer(Answer::reject()));
        let offers = offers.iter().enumerate();
        let always = offers.map(|(at, rule)| self.always(at, rule, approval, is_sent, cx));
        let always: Vec<_> = always.collect();
        let note = self.words("Or say what to do instead", window, cx);
        let note = field(&note, 30.)
            .bg(c.ground)
            .aria_label("What to do in place of this");
        activity()
            .rounded(u(10.))
            .p(u(14.))
            .gap(u(12.))
            .bg(c.amber_ground)
            .child(head)
            .children(from)
            .children(warning.map(|text| {
                div()
                    .id("plugin-warning")
                    .role(Role::Note)
                    .aria_label(format!("{question} {text}"))
                    .text_size(u(12.))
                    .text_color(c.amber_text)
                    .child(text)
            }))
            .child(self.wish(tool, cx))
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap(u(8.))
                    .child(once)
                    .children(always)
                    .child(deny)
                    .child(div().flex_1().min_w(u(160.)).child(note)),
            )
            .into_any_element()
    }

    fn tool(&mut self, tool: &Tool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if let ToolState::Asking {
            approval,
            offers,
            from,
        } = &tool.state
        {
            let request = self.request(tool, approval, offers, from.as_deref(), window, cx);
            let approval = approval.clone();
            let keys = cx.listener(move |row: &mut Self, event: &KeyDownEvent, window, cx| {
                // Only the keys of the question itself. Enter in the field for the note
                // sends the note, and must not allow the call.
                let is_here = row.focus.is_focused(window);
                if !is_here || row.answered.is_some() || event.keystroke.modifiers.modified() {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "enter" => row.answer(approval.clone(), Answer::approve(), cx),
                    "escape" => row.answer(approval.clone(), Answer::reject(), cx),
                    _ => {}
                }
            });
            if std::mem::take(&mut self.wants_keys) {
                window.focus(&self.focus, cx);
            }
            return div()
                .track_focus(&self.focus)
                .on_key_down(keys)
                .child(request)
                .into_any_element();
        }
        if tool.state != ToolState::Failed
            && let Some(steps) = tool.plan()
        {
            return plan(&steps, tool.is_over, cx);
        }
        if matches!(
            tool.name.as_str(),
            "shell_start" | "shell_stop" | "shell_read"
        ) {
            return self.job(tool, cx);
        }
        match tool.kind() {
            Kind::Shell => self.shell(tool, cx),
            Kind::Edit => self.edit(tool, cx),
            _ => self.call(tool, cx),
        }
    }

    /// A command: what it is, what it prints, and how it ended.
    fn shell(&self, tool: &Tool, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let command = tool.text("command").unwrap_or_default();
        let is_running = tool.state == ToolState::Running;
        let is_failed = tool.state == ToolState::Failed;
        let (ended, output) = match is_running {
            true => (String::new(), tool.output.as_str()),
            false => tool.ending(),
        };
        let shows_all = self.shows_all(false);
        // A command that runs or failed shows the end of what it printed.
        let is_open = is_running || shows_all || (is_failed && !output.is_empty());
        let head = tool_head()
            .id("head")
            .cursor_pointer()
            .on_click(self.toggle(shows_all, cx))
            .child(marker(sign(&tool.state, cx), cx))
            .child(name(tool.name.clone()));
        let head = match is_running {
            true => {
                let seconds = tool
                    .started
                    .map_or(0, |at| now().saturating_sub(at.0) / 1000);
                let text = format!("running \u{b7} {}", clock(seconds));
                head.child(end(text, cx).text_color(c.muted).text_size(u(13.)))
            }
            false => {
                let first = command.lines().next().unwrap_or_default().to_string();
                let took = tool.took.map(took).unwrap_or_default();
                let color = if is_failed { c.red } else { c.second };
                let ended = match took.is_empty() {
                    true => ended,
                    false => format!("{ended} \u{b7} {took}"),
                };
                head.child(code(cx).flex_1().min_w_0().truncate().child(first))
                    .child(end(ended, cx).text_color(color))
            }
        };
        if !is_open {
            return head.into_any_element();
        }
        let (tail, lines) = last_lines(output, TAIL);
        let shown = if shows_all { output } else { &tail };
        // The first line is in the head already when the command has ended.
        let has_more = is_running || command.lines().count() > 1;
        let whole = (has_more && (is_running || shows_all)).then(|| {
            let whole = block("command", &command, cx).pl(u(22.));
            match shown.is_empty() {
                true => whole,
                false => whole.border_b_1().border_color(c.line),
            }
        });
        let printed = (!shown.is_empty()).then(|| {
            let printed = block("output", shown, cx).pl(u(22.)).text_color(c.soft);
            match is_running {
                true => printed.bg(c.panel).rounded_b(u(7.)),
                false => printed,
            }
        });
        let rest = (lines > TAIL).then(|| {
            let text = match (shows_all, is_running) {
                (true, _) => "Show less".to_string(),
                (false, true) => format!("Follows the output \u{b7} show all {lines} lines"),
                (false, false) => format!("Show all {lines} lines"),
            };
            div()
                .id("rest")
                .w_full()
                .h(u(28.))
                .px(u(12.))
                .flex()
                .items_center()
                .border_t_1()
                .border_color(c.line)
                .text_size(u(12.))
                .text_color(c.second)
                .cursor_pointer()
                .on_click(self.toggle(shows_all, cx))
                .child(text)
        });
        activity()
            .child(head)
            .children(whole)
            .children(printed)
            .children(rest)
            .into_any_element()
    }

    /// A background command: what it is, how it went, and a way to the command in the
    /// Tasks panel.
    fn job(&self, tool: &Tool, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let is_failed = tool.state == ToolState::Failed;
        let is_open = self.shows_all(false) || tool.state == ToolState::Running;
        let about = match tool.name.as_str() {
            "shell_start" => tool
                .text("command")
                .unwrap_or_default()
                .lines()
                .next()
                .unwrap_or_default()
                .to_string(),
            "shell_stop" | "shell_read" => format!("job {}", tool.text("id").unwrap_or_default()),
            _ => tool.arguments_line(),
        };
        let time = match (&tool.state, tool.took) {
            (ToolState::Failed, Some(millis)) => format!("failed \u{b7} {}", took(millis)),
            (_, Some(millis)) => took(millis),
            _ => tool.state_text().to_string(),
        };
        let time = end(time, cx).text_color(match is_failed {
            true => c.red,
            false => c.second,
        });
        let link = tool.job_id().map(|id| {
            let open_id = id.clone();
            let open = cx.listener(move |_, _, _, cx| cx.emit(RowEvent::Job(open_id.clone())));
            small_button("show-job", "Show job")
                .accessibility_label(format!("Show job {id}"))
                .on_click(open)
        });
        let head = tool_head()
            .id("head")
            .cursor_pointer()
            .on_click(self.toggle(is_open, cx))
            .child(marker(sign(&tool.state, cx), cx))
            .child(name(tool.name.clone()))
            .child(
                code(cx)
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(c.second)
                    .child(about),
            )
            .children(link)
            .child(time);
        if !is_open {
            let why = (is_failed && !tool.output.is_empty()).then(|| {
                let first = tool.output.lines().next().unwrap_or_default().to_string();
                let line = div().w_full().px(u(12.)).pb(u(8.)).truncate();
                line.text_size(u(12.)).text_color(c.red).child(first)
            });
            return activity().child(head).children(why).into_any_element();
        }
        let result = (!tool.output.is_empty()).then(|| {
            block("job-output", &tool.output, cx)
                .pl(u(22.))
                .text_color(c.soft)
        });
        activity().child(head).children(result).into_any_element()
    }

    /// A change of a file. Only an approval shows it before the user opens it.
    fn edit(&self, tool: &Tool, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let is_failed = tool.state == ToolState::Failed;
        let is_open = !self.diff.is_empty() && self.shows_all(false);
        let (verb, about) = match (tool.name.as_str(), &tool.state) {
            ("write_file", ToolState::Running) => ("Writes", IconName::FilePlus),
            (_, ToolState::Running) => ("Edits", IconName::Pencil),
            ("write_file", _) => ("Wrote", IconName::FilePlus),
            _ => ("Edited", IconName::Pencil),
        };
        let start = match &tool.state {
            ToolState::Done => icon(about, 13.).into_any_element(),
            state => sign(state, cx),
        };
        let of = |sign: Sign| self.diff.iter().filter(|(of, _)| *of == sign).count();
        let (added, removed) = (of(Sign::Added), of(Sign::Removed));
        let path = tool.text("path").unwrap_or_default();
        let head = tool_head()
            .id("head")
            .cursor_pointer()
            .on_click(self.toggle(is_open, cx))
            .child(marker(start, cx))
            .child(name(if is_failed { "Not changed" } else { verb }))
            .child(code(cx).flex_1().min_w_0().truncate().child(path))
            .child(counts(added, removed, cx).text_size(u(12.)).gap(u(8.)))
            .children((!is_open).then(|| icon(IconName::ChevronRight, 13.).text_color(c.muted)));
        let why = (is_failed && !tool.output.is_empty()).then(|| {
            let first = tool.output.lines().next().unwrap_or_default().to_string();
            let line = div().w_full().px(u(12.)).pb(u(8.)).text_size(u(12.));
            line.text_color(c.red).child(first)
        });
        activity()
            .child(head)
            .children(is_open.then(|| self.diff(cx).rounded(u(6.))))
            .children(why)
            .into_any_element()
    }

    fn web_search(
        &self,
        status: SearchStatus,
        query: Option<&str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (state, label) = match status {
            SearchStatus::Starting => (ToolState::Running, Some("starting…")),
            SearchStatus::Searching => (ToolState::Running, Some("searching…")),
            SearchStatus::Completed => (ToolState::Done, None),
            SearchStatus::Failed => (ToolState::Failed, Some("failed")),
        };
        let query = query.unwrap_or_default();
        let is_open = !query.is_empty() && self.shows_all(false);
        let head = tool_head()
            .child(marker(sign(&state, cx), cx))
            .child(name("web_search"))
            .child(
                code(cx)
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(query.to_owned()),
            )
            .children(label.map(|text| {
                let label = end(text, cx);
                if state == ToolState::Failed {
                    label.text_color(colors(cx).red)
                } else {
                    label
                }
            }));
        if query.is_empty() {
            return head.into_any_element();
        }
        let head = head
            .id("head")
            .cursor_pointer()
            .on_click(self.toggle(is_open, cx));
        activity()
            .child(head)
            .children(is_open.then(|| block("query", query, cx).pl(u(22.))))
            .into_any_element()
    }

    /// A call without a picture of its own: the name, the arguments and the result.
    fn call(&self, tool: &Tool, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let is_failed = tool.state == ToolState::Failed;
        let is_open = self.shows_all(false);
        let about = match tool.kind() {
            Kind::Script => String::new(),
            _ => tool.arguments_line(),
        };
        let time = match (&tool.state, tool.took) {
            (ToolState::Failed, Some(millis)) => format!("failed \u{b7} {}", took(millis)),
            (_, Some(millis)) => took(millis),
            _ => tool.state_text().to_string(),
        };
        let time = end(time, cx).text_color(if is_failed { c.red } else { c.second });
        let head = tool_head()
            .id("head")
            .cursor_pointer()
            .on_click(self.toggle(is_open, cx))
            .child(marker(sign(&tool.state, cx), cx))
            .child(name(tool.name.clone()))
            .child(
                code(cx)
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(c.second)
                    .child(about),
            )
            .child(time);
        if !is_open {
            // Why it failed, without a click.
            let why = (is_failed && !tool.output.is_empty()).then(|| {
                let first = tool.output.lines().next().unwrap_or_default().to_string();
                let line = div().w_full().px(u(12.)).pb(u(8.)).truncate();
                line.text_size(u(12.)).text_color(c.red).child(first)
            });
            return activity().child(head).children(why).into_any_element();
        }
        let asked = match tool.kind() {
            Kind::Script => tool.text("code").unwrap_or_default(),
            _ => tool.arguments.clone(),
        };
        let result = (!tool.output.is_empty()).then(|| {
            let result = block("output", &tool.output, cx)
                .pl(u(22.))
                .text_color(c.soft);
            result.border_t_1().border_color(c.line)
        });
        activity()
            .child(head)
            .child(block("arguments", &asked, cx).pl(u(22.)))
            .children(result)
            .into_any_element()
    }

    /// The quiet line of a thought and of calls that only look. A click opens it.
    fn quiet(
        &self,
        title: String,
        is_running: bool,
        is_open: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let c = colors(cx);
        let start = match (is_running, is_open) {
            (true, _) => Busy::new("busy", 12.).color(c.muted).into_any_element(),
            (false, true) => icon(IconName::ChevronDown, 13.).into_any_element(),
            (false, false) => icon(IconName::ChevronRight, 13.).into_any_element(),
        };
        tool_head()
            .id("head")
            .text_color(c.muted)
            .cursor_pointer()
            .hover(|style| style.text_color(c.text))
            .on_click(self.toggle(is_open, cx))
            .child(marker(start, cx))
            .child(div().min_w_0().truncate().child(title))
    }

    /// The line that opens and closes the work of a finished turn.
    fn work(&self, summary: WorkSummary, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let is_open = self.shows_all(false);
        let title = summary.title();
        let start = match is_open {
            true => icon(IconName::ChevronDown, 13.).into_any_element(),
            false => icon(IconName::ChevronRight, 13.).into_any_element(),
        };
        let toggle = Button::new("work")
            .ghost()
            .min_w_0()
            .h(u(26.))
            .px(u(0.))
            .justify_start()
            .text_color(if summary.failed > 0 { c.red } else { c.second })
            .aria_expanded(is_open)
            .accessibility_label(title.clone())
            .on_click(self.toggle_work(is_open, cx))
            .child(
                h_flex()
                    .min_w_0()
                    .gap(u(8.))
                    .child(start)
                    .child(div().min_w_0().truncate().child(title)),
            );
        let review = (summary.files > 0).then(|| {
            let edits = match summary.files {
                1 => "1 file edited".to_owned(),
                n => format!("{n} files edited"),
            };
            let show = cx.listener(|_, _, _, cx| cx.emit(RowEvent::Review));
            Button::new("review-work")
                .ghost()
                .h(u(26.))
                .px(u(4.))
                .text_color(c.accent)
                .accessibility_label(format!("Review edits in workspace, {edits}"))
                .tooltip("Open Review")
                .child(div().text_size(u(13.)).child(edits))
                .child(icon(IconName::ChevronRight, 12.))
                .on_click(show)
        });
        h_flex()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .gap_x(u(8.))
            .child(toggle)
            .children(review)
            .into_any_element()
    }

    /// Calls that only look: one line, which opens to one line for each.
    fn reads(
        &self,
        thought: Option<&(String, u64)>,
        tools: &[Tool],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = colors(cx);
        let is_failed = |tool: &&Tool| tool.state == ToolState::Failed;
        let failed = tools.iter().filter(is_failed).count();
        let is_running = tools.iter().any(|tool| tool.state == ToolState::Running);
        let is_open = self.shows_all(false);
        let title = looked_title(thought.map(|(_, seconds)| *seconds), tools);
        let head = self.quiet(title, is_running, is_open, cx);
        let head = head.children((failed > 0).then(|| {
            let line = div().flex_none().text_color(c.red);
            line.child(format!("{failed} failed"))
        }));
        if !is_open {
            return head.into_any_element();
        }
        let thought = thought.filter(|(text, _)| !text.is_empty());
        let thought = thought.map(|(text, _)| {
            let text = SharedString::from(text.clone());
            let line = div().w_full().pl(u(19.)).pb(u(4.));
            line.text_color(c.second).child(text)
        });
        let lines = tools.iter().map(|tool| {
            let found = match &tool.state {
                ToolState::Running => end("running", cx),
                ToolState::Failed => end("failed", cx).text_color(c.red),
                _ => end(tool.found(), cx),
            };
            h_flex()
                .w_full()
                .min_h(u(26.))
                .pl(u(19.))
                .gap(u(8.))
                .child(
                    div()
                        .flex_none()
                        .w(u(72.))
                        .text_color(c.muted)
                        .child(tool.name.clone()),
                )
                .child(
                    code(cx)
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(tool.what_it_reads()),
                )
                .child(found)
        });
        activity()
            .child(head)
            .children(thought)
            .children(lines)
            .into_any_element()
    }

    fn thought(&self, text: &str, seconds: Option<u64>, cx: &mut Context<Self>) -> AnyElement {
        let is_running = seconds.is_none();
        // While it comes, the user reads along.
        let is_open = !text.is_empty() && self.shows_all(is_running);
        let head = self.quiet(thought_title(seconds), is_running, is_open, cx);
        let body = is_open.then(|| {
            let body = div().w_full().pl(u(19.)).text_color(colors(cx).second);
            body.child(SharedString::from(text.to_string()))
        });
        v_flex()
            .w_full()
            .gap(u(4.))
            .child(head)
            .children(body)
            .into_any_element()
    }

    /// What the row says about the files, below the line with the numbers.
    fn restore_part(&self, turn: &TurnId, cx: &mut Context<Self>) -> Option<AnyElement> {
        let line = || {
            h_flex()
                .flex_wrap()
                .gap(u(8.))
                .text_color(colors(cx).second)
        };
        match &self.restore {
            Restore::No => None,
            Restore::Asked(files) if files.is_empty() => {
                let text = "No file changed since the start of this turn.";
                let said = div().id("no-restore").role(Role::Status).aria_label(text);
                Some(line().child(said.child(text)).into_any_element())
            }
            Restore::Asked(files) => {
                let shown: Vec<&str> = files.iter().take(8).map(String::as_str).collect();
                let more = match files.len() - shown.len() {
                    0 => String::new(),
                    n => format!(" and {n} more"),
                };
                let text = format!(
                    "These files go back to how they were before this turn: {}{more}. Your \
                     own changes of them since then go back too.",
                    shown.join(", ")
                );
                let of = turn.clone();
                let back = cx.listener(move |_, _, _, cx| cx.emit(RowEvent::Restore(of.clone())));
                let keep = cx.listener(|row: &mut Self, _, _, cx| row.restored(None, cx));
                let label = match files.len() {
                    1 => "Put 1 file back".to_string(),
                    n => format!("Put {n} files back"),
                };
                let said = div()
                    .id("restore")
                    .role(Role::Alert)
                    .aria_label(text.clone());
                let buttons = line()
                    .child(button("put-back", label).danger().on_click(back))
                    .child(button("keep-files", "Keep").on_click(keep));
                let all = v_flex().gap(u(8.)).child(said.child(text)).child(buttons);
                Some(all.into_any_element())
            }
            Restore::Done(saved) => {
                let text = "The files are as they were before this turn.";
                let saved = saved.clone();
                let undo = cx.listener(move |_, _, _, cx| {
                    cx.emit(RowEvent::UndoRestore(saved.clone()));
                });
                let undo = button("undo-restore", "Undo")
                    .accessibility_label("Undo the restore of the files")
                    .on_click(undo);
                let said = div().id("restored").role(Role::Status).aria_label(text);
                Some(
                    line()
                        .child(said.child(text))
                        .child(undo)
                        .into_any_element(),
                )
            }
        }
    }

    /// The end of a turn, with the changes first when there are files to review.
    fn footer(&self, footer: &Footer, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let changed = self.changed.filter(|changed| changed.files > 0);
        // A conversation has many turns. The name of a button says which one it is
        // for, with the start of the reply.
        let words: Vec<&str> = footer.reply.split_whitespace().collect();
        let which: String = words.join(" ").chars().take(40).collect();

        let problem = footer.problem.clone().map(|problem| match footer.is_error {
            true => card(cx)
                .px(u(12.))
                .py(u(10.))
                .gap(u(4.))
                .border_color(c.red_edge)
                .bg(c.red_ground)
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c.red)
                        .child("The turn failed"),
                )
                .child(problem.trim_start_matches("Failed: ").to_string()),
            false => div().text_color(c.second).child(problem),
        });

        let reply = footer.reply.clone();
        let has_reply = !reply.is_empty();
        let copy = move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
            cx.write_to_clipboard(ClipboardItem::new_string(reply.clone()));
        };
        let of = footer.turn.clone();
        let restore = cx.listener(move |_, _, _, cx| cx.emit(RowEvent::AskRestore(of.clone())));
        let seq = footer.seq;
        let fork = cx.listener(move |_, _, _, cx| cx.emit(RowEvent::Fork(seq)));
        // Not for a turn that failed or stopped: there is nothing to go on from.
        let can_fork = footer.problem.is_none();
        let (copy_name, restore_name, fork_name) = (
            "Copy the reply",
            format!("Put the files back to before: {which}"),
            format!("Fork the conversation after: {which}"),
        );

        // The summary counts successful editing calls by path. The change totals
        // here are from the workspace snapshot and can include shell edits too.
        let review = changed.map(|changed| {
            let files = match changed.files {
                1 => "1 file".to_string(),
                n => format!("{n} files"),
            };
            let show = cx.listener(|_, _, _, cx| cx.emit(RowEvent::Review));
            Button::new("review")
                .ghost()
                .h(u(26.))
                .px(u(6.))
                .text_color(c.accent)
                .bg(c.tab)
                .accessibility_label(format!("Review changes, {files} changed"))
                .child(
                    h_flex()
                        .gap(u(6.))
                        .text_size(u(12.))
                        .child("Review")
                        .child(counts(changed.added, changed.removed, cx)),
                )
                .on_click(show)
        });
        let small = |id: &'static str, name: IconName, tooltip: String| {
            icon_button(id, icon(name, 13.), tooltip)
                .size(u(26.))
                .text_color(c.muted)
        };
        let copy =
            has_reply.then(|| small("copy", IconName::Copy, copy_name.to_string()).on_click(copy));
        let fork = can_fork.then(|| small("fork", IconName::GitFork, fork_name).on_click(fork));
        let restore = small("restore", IconName::Undo2, restore_name).on_click(restore);
        let actions = h_flex()
            .gap(u(2.))
            .children(review)
            .children(copy)
            .children(fork)
            .child(restore);
        let line = h_flex()
            .w_full()
            .flex_wrap()
            .gap(u(8.))
            .text_size(u(12.))
            .text_color(c.muted)
            .child(actions)
            .child(footer_line(footer));
        v_flex()
            .w_full()
            .gap(u(8.))
            .children(problem)
            .child(line)
            .children(self.restore_part(&footer.turn, cx))
            .into_any_element()
    }

    /// What the user said.
    fn message(&self, text: &str, cx: &App) -> AnyElement {
        let c = colors(cx);
        let said = text.to_string();
        let copy = move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
            cx.write_to_clipboard(ClipboardItem::new_string(said.clone()));
        };
        let copy = icon_button("copy", icon(IconName::Copy, 13.), "Copy the message")
            .size(u(24.))
            .text_color(c.muted)
            .on_click(copy);
        let prompt = if !text.contains('\n') && text.chars().count() <= 100 {
            headline(22., cx)
        } else {
            div().text_size(u(15.)).line_height(u(23.))
        };
        v_flex()
            .group("message")
            .relative()
            .w_full()
            .gap(u(6.))
            .child(
                h_flex()
                    .gap(u(7.))
                    .text_color(c.accent)
                    .text_size(u(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(div().w(u(14.)).h(u(2.)).bg(c.accent))
                    .child("You"),
            )
            .child(prompt.w_full().child(SharedString::from(text.to_string())))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .right_0()
                    .rounded(u(6.))
                    .bg(c.ground)
                    .opacity(0.)
                    .group_hover("message", |style| style.opacity(1.))
                    .child(copy),
            )
            .into_any_element()
    }

    /// Another session that the agent started for a part of the work.
    fn child(
        &self,
        session: &SessionId,
        agent: &str,
        task: Option<&str>,
        outcome: Option<&str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = colors(cx);
        let outcome = outcome.unwrap_or("running");
        let id = session.clone();
        let show = cx.listener(move |_, _, _, cx| cx.emit(RowEvent::Show(id.clone())));
        let title = match task.and_then(|task| task.lines().next()) {
            Some(task) => format!("{agent} \u{b7} {task}"),
            None => agent.to_string(),
        };
        let open = Button::new("child")
            .ghost()
            .h(u(28.))
            .px(u(8.))
            .accessibility_label(format!("Session of {agent}: {outcome}"))
            .child(
                div()
                    .text_size(u(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Open"),
            )
            .on_click(show);
        let texts = v_flex()
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(title),
            )
            .child(
                div()
                    .truncate()
                    .text_size(u(12.))
                    .text_color(c.muted)
                    .child(format!("Child session \u{b7} {outcome}")),
            );
        let line = h_flex()
            .w_full()
            .pl(u(12.))
            .pr(u(6.))
            .py(u(7.))
            .gap(u(10.))
            .child(icon(IconName::Bot, 15.))
            .child(texts)
            .child(open);
        card(cx).child(line).into_any_element()
    }

    fn draw(
        &mut self,
        entry: &Entry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let c = colors(cx);
        Some(match entry {
            Entry::User(text) => self.message(text, cx),
            Entry::Assistant(_) => self.markdown(15., cx)?.into_any_element(),
            Entry::Thought { text, seconds } => self.thought(text, *seconds, cx),
            Entry::WebSearch { status, query } => self.web_search(*status, query.as_deref(), cx),
            Entry::Tool(tool) => self.tool(tool, window, cx),
            Entry::Reads { thought, tools } => self.reads(thought.as_ref(), tools, cx),
            Entry::Child {
                session,
                agent,
                task,
                outcome,
            } => self.child(session, agent, task.as_deref(), outcome.as_deref(), cx),
            Entry::Retry { error, wait_ms } => {
                let wait = duration(wait_ms.div_ceil(1000));
                h_flex()
                    .w_full()
                    .gap(u(8.))
                    .text_color(c.amber_text)
                    .child(icon(IconName::RotateCcw, 13.))
                    .child(format!(
                        "The model call failed: {error}. Trying again in {wait}."
                    ))
                    .into_any_element()
            }
            Entry::Divider(text) => {
                let rule = || div().flex_1().h(gpui::px(1.)).bg(c.edge);
                h_flex()
                    .w_full()
                    .gap(u(10.))
                    .text_size(u(12.))
                    .text_color(c.muted)
                    .child(rule())
                    .child(SharedString::from(text.clone()))
                    .child(rule())
                    .into_any_element()
            }
            Entry::Footer(footer) => self.footer(footer, cx),
            Entry::Work(summary) => self.work(*summary, cx),
            Entry::Asked {
                question,
                ask,
                is_plan,
                reply,
            } => match is_plan {
                true => self.proposal(question, ask, reply.as_ref(), window, cx),
                false => self.question(question, ask, reply.as_ref(), window, cx),
            },
            Entry::Pictures(pictures) => {
                let small = pictures.iter().map(|picture| {
                    let source = picture.0.clone();
                    gpui::img(source)
                        .max_h(u(160.))
                        .max_w(u(240.))
                        .rounded(u(8.))
                        .border_1()
                        .border_color(c.line)
                });
                let line = h_flex().flex_wrap().gap(u(8.)).children(small);
                line.into_any_element()
            }
            Entry::Gone => return None,
        })
    }
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.unwrap_or_default().as_millis() as u64
}

/// How code inside of a sentence looks.
fn inline_code(cx: &App) -> StyleRefinement {
    StyleRefinement::default()
        .bg(colors(cx).code)
        .rounded(u(4.))
        .px(u(4.))
        .text_size(u(12.5))
}

/// The plan of the agent, with the state of each step. After the end of the turn nothing
/// turns any more.
fn plan(steps: &[transcript::Step], is_over: bool, cx: &App) -> AnyElement {
    let c = colors(cx);
    let done = steps.iter().filter(|s| s.state == StepState::Done).count();
    let head = h_flex()
        .w_full()
        .gap(u(8.))
        .child(marker(
            icon(IconName::ListChecks, 14.).text_color(c.accent),
            cx,
        ))
        .child(
            div()
                .flex_1()
                .font_weight(FontWeight::SEMIBOLD)
                .child("Plan"),
        )
        .child(
            div()
                .text_color(c.muted)
                .child(format!("{done} of {}", steps.len())),
        );
    let lines = steps.iter().enumerate().map(|(at, step)| {
        let text = div().flex_1().min_w_0().child(step.text.clone());
        let (sign, text) = match step.state {
            StepState::Done => (
                icon(IconName::Check, 13.)
                    .text_color(c.green)
                    .into_any_element(),
                text.text_color(c.muted),
            ),
            StepState::Now => (
                match is_over {
                    true => icon(IconName::CircleDashed, 13.)
                        .text_color(c.blue)
                        .into_any_element(),
                    false => Busy::new(("step", at), 13.).into_any_element(),
                },
                text.font_weight(FontWeight::MEDIUM),
            ),
            StepState::ToDo => (
                icon(IconName::Circle, 12.)
                    .text_color(c.faint)
                    .into_any_element(),
                text,
            ),
        };
        // In the middle of the first line of the text.
        let place = h_flex().flex_none().w(u(13.)).h(u(19.5)).justify_center();
        h_flex()
            .w_full()
            .items_start()
            .gap(u(8.))
            .child(place.child(sign))
            .child(text)
    });
    activity()
        .gap(u(6.))
        .child(head)
        .child(v_flex().w_full().pl(u(22.)).gap(u(5.)).children(lines))
        .into_any_element()
}

/// What the user answered to a question.
fn said(ask: &Question, reply: &Reply) -> SharedString {
    match reply {
        Reply::Skipped => "You left it to the agent.".into(),
        reply => format!("You: {}", ask.said(reply)).into(),
    }
}

/// The plan in a question about one, without the sentence before it.
fn plan_text(entry: &Entry) -> String {
    let Entry::Asked { ask, .. } = entry else {
        return String::new();
    };
    let text = ask.text.split_once("\n\n").map(|(_, plan)| plan);
    text.unwrap_or(&ask.text).to_string()
}

/// What a turn took: the time, the tokens, and the cost when it is known.
fn footer_line(footer: &Footer) -> String {
    let usage = &footer.usage;
    let mut parts = vec![
        duration(footer.seconds),
        format!("{} in", tokens(usage.input)),
        format!("{} out", tokens(usage.output)),
    ];
    if usage.cache_read > 0 {
        parts.insert(2, format!("{} cached", tokens(usage.cache_read)));
    }
    if let Some(cost) = usage.cost {
        parts.push(format!("${:.3}", cost.usd));
    }
    parts.join(" \u{b7} ")
}

/// What a screen reader says.
fn label(entry: &Entry) -> (Role, String) {
    let with = |title: String, text: &str| format!("{title} {text}").trim().to_string();
    match entry {
        Entry::User(text) => (Role::Article, format!("You: {text}")),
        Entry::Assistant(text) => (Role::Article, format!("Answer: {text}")),
        Entry::Thought { text, seconds } => (Role::Note, with(thought_title(*seconds), text)),
        Entry::Tool(tool) => {
            // The whole call only when there is something to decide.
            let about = match tool.state {
                ToolState::Asking { .. } => tool.arguments.clone(),
                _ => tool.headline(),
            };
            let label = format!("Tool {}, {} {about}", tool.name, tool.state_text());
            (Role::Group, label)
        }
        Entry::Reads { thought, tools } => {
            let seconds = thought.as_ref().map(|(_, seconds)| *seconds);
            let text = thought.as_ref().map_or("", |(text, _)| text);
            (Role::Group, with(looked_title(seconds, tools), text))
        }
        Entry::WebSearch { status, query } => {
            (Role::Status, search_label(*status, query.as_deref()))
        }
        Entry::Child { agent, .. } => (Role::Group, format!("Session of {agent}")),
        Entry::Retry { error, wait_ms } => {
            let wait = duration(wait_ms.div_ceil(1000));
            (
                Role::Status,
                format!("The model call failed: {error}. Trying again in {wait}"),
            )
        }
        Entry::Divider(text) => (Role::Note, text.clone()),
        Entry::Footer(footer) => {
            let what = match (&footer.problem, footer.is_error) {
                (None, _) => "The turn is done".to_string(),
                (Some(problem), true) => format!("The turn failed. {problem}"),
                (Some(problem), false) => format!("The turn was cancelled. {problem}"),
            };
            (Role::Note, format!("{what}. {}", footer_line(footer)))
        }
        // The summary itself is the button that opens and closes the work.
        Entry::Work(_) => (Role::Note, String::new()),
        Entry::Asked { ask, reply, .. } => {
            let label = match reply {
                None => format!("Question: {}", ask.text),
                Some(Reply::Skipped) => format!("Question, left to the agent: {}", ask.text),
                Some(reply) => format!("Question: {} You: {}", ask.text, ask.said(reply)),
            };
            (Role::Article, label)
        }
        Entry::Pictures(pictures) => {
            let label = match pictures.len() {
                1 => "With 1 picture".to_string(),
                n => format!("With {n} pictures"),
            };
            (Role::Note, label)
        }
        Entry::Gone => (Role::Note, String::new()),
    }
}

impl Render for Row {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The drawing reads the entry and changes other parts of the row.
        let entry = std::mem::replace(&mut self.entry, Entry::Gone);
        let content = self.draw(&entry, window, cx);
        // The next turn is something new, so there is more room before it.
        let on_line = matches!(
            entry,
            Entry::Tool(_) | Entry::Reads { .. } | Entry::Thought { .. } | Entry::WebSearch { .. }
        ) && is_asking(&entry).is_none();
        let below = match entry {
            Entry::Footer(_) => 34.,
            Entry::User(_) => 20.,
            _ if on_line => 6.,
            _ => 14.,
        };
        self.entry = entry;
        let row = div().id("row");
        let Some(content) = content else {
            return row;
        };
        let (role, label) = self.label.clone();
        let mut line = div()
            .relative()
            .w_full()
            .max_w(u(720.))
            .mx_auto()
            .pb(u(below));
        if on_line {
            // A conversation scrolls one entry at a time. Every row draws its own
            // part of the line, including the space before the next one.
            line = line.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(u(7.))
                    .w(gpui::px(1.))
                    .bg(colors(cx).edge),
            );
        }
        row.role(role)
            .aria_label(label)
            .w_full()
            .px(u(28.))
            .text_size(u(13.))
            .child(line.child(content))
    }
}
