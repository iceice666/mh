//! One entry of the conversation, as the user sees it.

use contract_agent::{
    Answer, ApprovalId, Question, QuestionId, Remember, Reply, Rule, RuleScope, Seq, SessionId,
    TurnId,
};
use contract_workspace::SnapshotId;
use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, EventEmitter, FocusHandle,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::text::{TextView, TextViewState};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, h_flex, v_flex,
};

use crate::transcript::{
    self, Entry, Footer, Kind, Sign, Tool, ToolState, diff_lines, duration, reads_headline, tokens,
};

/// The most lines of a change that a row shows.
const MAX_DIFF: usize = 400;
/// How many lines of its output a command shows while it runs.
const TAIL: usize = 6;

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
    /// The row has another height now.
    Resized,
}

/// One entry of the conversation. It is an entity of its own, so that new text draws
/// only this one again.
pub struct Row {
    entry: Entry,
    /// The parsed text of the model.
    markdown: Option<Entity<TextViewState>>,
    /// Shows what a short row leaves out.
    is_open: bool,
    /// The user has answered this request.
    answered: Option<ApprovalId>,
    /// How long a rule of the answer is kept.
    scope: RuleScope,
    /// What the model should do in place of a call that the user rejects.
    note: Option<(Entity<InputState>, Subscription)>,
    /// Gets the keys of a request: Enter allows it once, and Escape rejects it.
    focus: FocusHandle,
    /// How many files the turn changed, for the row at its end.
    changed: Option<usize>,
    /// How far the user is with putting the files back to before this turn.
    restore: Restore,
    /// The options of a question that the user has chosen, when it takes several.
    chosen: Vec<usize>,
    /// The question whose reply is on its way.
    replied: Option<QuestionId>,
    /// The request should get the keys with the next frame.
    wants_keys: bool,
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
        } => Some((question, ask)),
        _ => None,
    }
}

fn is_asking(entry: &Entry) -> Option<&ApprovalId> {
    match entry {
        Entry::Tool(Tool {
            state: ToolState::Asking { approval, .. },
            ..
        }) => Some(approval),
        _ => None,
    }
}

impl Row {
    pub fn new(entry: Entry, cx: &mut Context<Self>) -> Self {
        let mut row = Self {
            entry: Entry::Gone,
            markdown: None,
            is_open: false,
            answered: None,
            scope: RuleScope::Session,
            note: None,
            focus: cx.focus_handle(),
            changed: None,
            restore: Restore::No,
            chosen: Vec::new(),
            replied: None,
            wants_keys: false,
        };
        row.set(entry, cx);
        row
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

    /// What the row says about the files, below the line with the numbers.
    fn restore_part(&self, turn: &TurnId, cx: &mut Context<Self>) -> Option<AnyElement> {
        let line = h_flex().flex_wrap().gap_2().items_center();
        match &self.restore {
            Restore::No => None,
            Restore::Asked(files) if files.is_empty() => {
                let text = "No file changed since the start of this turn.";
                let said = div().id("no-restore").role(Role::Status).aria_label(text);
                Some(line.child(said.child(text)).into_any_element())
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
                let yes = Button::new("put-back").label(label).danger().xsmall();
                let no = Button::new("keep-files").label("Keep").ghost().xsmall();
                let said = div()
                    .id("restore")
                    .role(Role::Alert)
                    .aria_label(text.clone());
                let all = v_flex().gap_1().child(said.child(text));
                let all = all.child(line.child(yes.on_click(back)).child(no.on_click(keep)));
                Some(all.into_any_element())
            }
            Restore::Done(saved) => {
                let text = "The files are as they were before this turn.";
                let saved = saved.clone();
                let undo = cx.listener(move |_, _, _, cx| {
                    cx.emit(RowEvent::UndoRestore(saved.clone()));
                });
                let button = Button::new("undo-restore").label("Undo").ghost().xsmall();
                let button = button.accessibility_label("Undo the restore of the files");
                let said = div().id("restored").role(Role::Status).aria_label(text);
                Some(
                    line.child(said.child(text))
                        .child(button.on_click(undo))
                        .into_any_element(),
                )
            }
        }
    }

    /// The row at the end of a turn.
    pub fn is_footer(&self) -> bool {
        matches!(self.entry, Entry::Footer(_))
    }

    /// The turn changed this many files.
    pub fn set_changed(&mut self, files: usize, cx: &mut Context<Self>) {
        self.changed = Some(files);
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
        if is_asking(&entry).is_none() && asked(&entry).is_none() {
            self.note = None;
        }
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

    /// The field for an answer in the user's own words.
    fn own_words(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some((input, _)) = &self.note {
            return input.clone();
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Or write your answer"));
        let on_input = cx.subscribe(&input, |row: &mut Self, input, event: &InputEvent, cx| {
            if let InputEvent::PressEnter { .. } = event
                && let Some((question, _)) = asked(&row.entry)
            {
                let text = input.read(cx).value().trim().to_string();
                if !text.is_empty() {
                    row.reply(question.clone(), Reply::Text(text), cx);
                }
            }
        });
        self.note = Some((input.clone(), on_input));
        input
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
        let theme = cx.theme();
        let (muted, border, warning) = (theme.muted_foreground, theme.border, theme.warning);
        let card = v_flex().gap_2().p_2().border_1().rounded_md().text_sm();
        let text = div().font_weight(gpui::FontWeight::MEDIUM);
        let text = text.child(SharedString::from(ask.text.clone()));
        // The reply is there, or on its way: nothing is left to choose.
        if let Some(reply) = reply {
            let said = match reply {
                Reply::Skipped => "You left it to the agent.".to_string(),
                reply => format!("You: {}", ask.said(reply)),
            };
            let said = div().text_color(muted).child(SharedString::from(said));
            return card
                .border_color(border)
                .child(text)
                .child(said)
                .into_any_element();
        }
        let is_sent = self.replied.as_ref() == Some(question);
        let mut options = Vec::new();
        for (at, option) in ask.options.iter().enumerate() {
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
            let button = Button::new(("option", at)).label(option.label.clone());
            let button = button.outline().small().selected(self.chosen.contains(&at));
            let about = option.description.clone().map(|about| {
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(SharedString::from(about))
            });
            let line = h_flex().gap_2().items_center();
            let line = line.child(button.disabled(is_sent).on_click(choose));
            options.push(line.children(about));
        }
        let several = ask.multiple.then(|| {
            let id = question.clone();
            let send = cx.listener(move |row: &mut Self, _, _, cx| {
                let mut chosen = std::mem::take(&mut row.chosen);
                chosen.sort_unstable();
                row.reply(id.clone(), Reply::Options(chosen), cx);
            });
            let button = Button::new("choose")
                .label("Send the choice")
                .primary()
                .small();
            let is_off = is_sent || self.chosen.is_empty();
            button.disabled(is_off).on_click(send)
        });
        let id = question.clone();
        let skip = cx.listener(move |row: &mut Self, _, _, cx| {
            row.reply(id.clone(), Reply::Skipped, cx);
        });
        let skip_button = Button::new("skip")
            .label("Let the agent decide")
            .ghost()
            .small();
        let skip_button = skip_button.accessibility_label("Skip the question");
        let own = self.own_words(window, cx);
        card.border_color(warning)
            .child(text)
            .children(options)
            .child(Input::new(&own).small().aria_label("Your answer"))
            .child(
                h_flex()
                    .gap_2()
                    .children(several)
                    .child(skip_button.disabled(is_sent).on_click(skip)),
            )
            .into_any_element()
    }

    /// Lets the request take the keys, so that Enter and Escape answer it.
    pub fn take_keys(&mut self, cx: &mut Context<Self>) {
        self.wants_keys = true;
        cx.notify();
    }

    fn toggle(&mut self, cx: &mut Context<Self>) {
        self.is_open = !self.is_open;
        cx.emit(RowEvent::Resized);
        cx.notify();
    }

    fn answer(&mut self, approval: ApprovalId, answer: Answer, cx: &mut Context<Self>) {
        self.answered = Some(approval.clone());
        cx.emit(RowEvent::Answer(approval, answer));
        cx.notify();
    }

    /// The field for what the model should do in place of the call.
    fn note_field(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some((input, _)) = &self.note {
            return input.clone();
        }
        let hint = "Tell the model what to do in place of this";
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
        let on_input = cx.subscribe(&input, |row: &mut Self, input, event: &InputEvent, cx| {
            if let InputEvent::PressEnter { .. } = event
                && let Some(approval) = is_asking(&row.entry).cloned()
            {
                let note = input.read(cx).value().trim().to_string();
                let note = Some(note).filter(|note| !note.is_empty());
                row.answer(approval, Answer::Reject { note }, cx);
            }
        });
        self.note = Some((input.clone(), on_input));
        input
    }

    /// A block of text in the fixed font, which scrolls when it is long.
    fn block(&self, id: &'static str, text: &str, cx: &Context<Self>) -> AnyElement {
        div()
            .id(id)
            .max_h(px(320.))
            .overflow_y_scroll()
            .font_family(cx.theme().mono_font_family.clone())
            .text_xs()
            .child(SharedString::from(text.to_string()))
            .into_any_element()
    }

    /// The lines that a change removes and adds.
    fn diff(&self, old: &str, new: &str, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (added, removed, muted) = (theme.success, theme.danger, theme.muted_foreground);
        let lines = diff_lines(old, new);
        let more = lines.len().saturating_sub(MAX_DIFF);
        let shown = lines.into_iter().take(MAX_DIFF).map(|(sign, text)| {
            let (mark, color) = match sign {
                Sign::Same => (" ", muted),
                Sign::Added => ("+", added),
                Sign::Removed => ("-", removed),
            };
            div()
                .text_color(color)
                .child(SharedString::from(format!("{mark} {text}")))
        });
        let rest = (more > 0).then(|| {
            let line = div().text_color(muted);
            line.child(format!("… and {more} more lines"))
        });
        v_flex()
            .id("diff")
            .max_h(px(320.))
            .overflow_y_scroll()
            .font_family(theme.mono_font_family.clone())
            .text_xs()
            .children(shown)
            .children(rest)
            .into_any_element()
    }

    /// What a call does, in the form that fits its tool.
    fn body(&self, tool: &Tool, cx: &Context<Self>) -> AnyElement {
        match (tool.kind(), tool.change()) {
            (Kind::Edit, Some((old, new))) => self.diff(&old, &new, cx),
            (Kind::Shell, _) => {
                let command = tool.input["command"].as_str().unwrap_or_default();
                self.block("command", &transcript::readable(command), cx)
            }
            (Kind::Script, _) => {
                let code = tool.input["code"].as_str().unwrap_or_default();
                self.block("code", &transcript::readable(code), cx)
            }
            _ => self.block("arguments", &tool.arguments, cx),
        }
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
        let question = match (tool.kind(), tool.name.as_str()) {
            (Kind::Shell, _) => "Run this command?",
            (Kind::Edit, "write_file") => "Write this file?",
            (Kind::Edit, _) => "Edit this file?",
            (Kind::Script, _) => "Run this script?",
            _ => "Allow this call?",
        };
        let is_sent = self.answered.as_ref() == Some(approval);
        let answer = |answer: Answer| {
            let approval = approval.clone();
            cx.listener(move |row: &mut Self, _, _, cx| {
                row.answer(approval.clone(), answer.clone(), cx);
            })
        };
        let once = Button::new("approve").label("Allow once").primary().small();
        let once = once.accessibility_label("Approve");
        let deny = Button::new("reject").label("Deny").outline().small();
        let deny = deny.accessibility_label("Reject");
        let mut buttons = h_flex().gap_2().flex_wrap();
        buttons = buttons.child(once.disabled(is_sent).on_click(answer(Answer::approve())));
        for (at, rule) in offers.iter().enumerate() {
            let what = match &rule.prefix {
                Some(prefix) => format!("`{prefix}`"),
                None => rule.tool.clone(),
            };
            let keep = Answer::Approve {
                remember: Some(Remember {
                    rule: rule.clone(),
                    scope: self.scope,
                }),
            };
            let button = Button::new(("always", at)).outline().small();
            let button = button.label(format!("Always allow {what}"));
            buttons = buttons.child(button.disabled(is_sent).on_click(answer(keep)));
        }
        buttons = buttons.child(deny.disabled(is_sent).on_click(answer(Answer::reject())));

        // How long a rule is kept. Without a rule to keep, there is nothing to choose.
        let scopes = (!offers.is_empty()).then(|| {
            let choice = |id: &'static str, label: &'static str, scope: RuleScope| {
                let choose = cx.listener(move |row: &mut Self, _, _, cx| {
                    row.scope = scope;
                    cx.notify();
                });
                let button = Button::new(id).label(label).ghost().xsmall();
                button.selected(self.scope == scope).on_click(choose)
            };
            h_flex()
                .gap_1()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("Always means:")
                .child(choice("for-session", "this session", RuleScope::Session))
                .child(choice(
                    "for-directory",
                    "this directory",
                    RuleScope::Directory,
                ))
        });
        let note = self.note_field(window, cx);
        let from = from.map(|from| {
            let line = div().text_xs().text_color(cx.theme().muted_foreground);
            line.child(format!("Called by {from}"))
        });
        v_flex()
            .gap_2()
            .child(div().font_weight(gpui::FontWeight::MEDIUM).child(question))
            .children(from)
            .child(self.body(tool, cx))
            .child(buttons)
            .children(scopes)
            .child(
                Input::new(&note)
                    .small()
                    .aria_label("What to do in place of this"),
            )
            .into_any_element()
    }

    fn tool(&mut self, tool: &Tool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, border, danger) = (theme.muted_foreground, theme.border, theme.danger);
        let card = v_flex()
            .gap_2()
            .p_2()
            .border_1()
            .border_color(border)
            .rounded_md()
            .text_sm();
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
            return card
                .track_focus(&self.focus)
                .on_key_down(keys)
                .border_color(cx.theme().warning)
                .child(request)
                .into_any_element();
        }

        let toggle = cx.listener(|row: &mut Self, _, _, cx| row.toggle(cx));
        let time = tool.seconds.map(duration);
        let state = match (&tool.state, time) {
            (ToolState::Done, Some(time)) => time,
            (ToolState::Failed, Some(time)) => format!("failed after {time}"),
            _ => tool.state_text().to_string(),
        };
        let mark = if tool.kind() == Kind::Shell { "$ " } else { "" };
        let head = h_flex()
            .id("head")
            .gap_2()
            .cursor_pointer()
            .on_click(toggle)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(format!("{mark}{}", tool.headline())),
            )
            .child(match tool.state {
                ToolState::Failed => div().flex_none().text_color(danger).child(state),
                _ => div().flex_none().text_color(muted).child(state),
            });
        let mut card = card.child(head);
        let is_running = tool.state == ToolState::Running;
        if self.is_open {
            card = card.child(self.body(tool, cx));
            if !tool.output.is_empty() {
                card = card.child(self.block("output", &tool.output, cx));
            }
        } else if tool.kind() == Kind::Shell && is_running && !tool.output.is_empty() {
            // What the command prints now.
            card = card.child(self.block("tail", &tool.tail(TAIL), cx));
        } else if tool.state == ToolState::Failed && !tool.output.is_empty() {
            let first = tool.output.lines().next().unwrap_or_default().to_string();
            card = card.child(div().truncate().text_color(danger).child(first));
        }
        card.into_any_element()
    }

    /// Calls that only look: one line, which opens to one line for each.
    fn reads(&self, tools: &[Tool], cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, danger) = (theme.muted_foreground, theme.danger);
        let toggle = cx.listener(|row: &mut Self, _, _, cx| row.toggle(cx));
        let failed = tools
            .iter()
            .filter(|t| t.state == ToolState::Failed)
            .count();
        let is_running = tools.iter().any(|tool| tool.state == ToolState::Running);
        let state = match (is_running, failed) {
            (true, _) => Some(div().text_color(muted).child("running")),
            (false, 0) => None,
            (false, n) => Some(div().text_color(danger).child(format!("{n} failed"))),
        };
        let head = h_flex()
            .id("head")
            .gap_2()
            .cursor_pointer()
            .text_color(muted)
            .on_click(toggle)
            .child(div().min_w_0().truncate().child(reads_headline(tools)))
            .children(state);
        let each = (self.is_open && tools.len() > 1).then(|| {
            let lines = tools.iter().map(|tool| {
                let color = match tool.state {
                    ToolState::Failed => danger,
                    _ => muted,
                };
                let line = div().pl_3().truncate().text_color(color);
                line.child(tool.headline())
            });
            v_flex().children(lines)
        });
        v_flex()
            .text_sm()
            .child(head)
            .children(each)
            .into_any_element()
    }

    fn thought(&self, text: &str, seconds: Option<u64>, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let toggle = cx.listener(|row: &mut Self, _, _, cx| row.toggle(cx));
        let head = thought_title(seconds);
        // While it comes, the user reads along.
        let is_shown = !text.is_empty() && (self.is_open || seconds.is_none());
        v_flex()
            .text_sm()
            .text_color(muted)
            .child(
                div()
                    .id("head")
                    .when(!text.is_empty(), |head| {
                        head.cursor_pointer().on_click(toggle)
                    })
                    .child(head),
            )
            .when(is_shown, |all| {
                let body = div().pl_3().border_l_1().border_color(cx.theme().border);
                all.child(body.child(SharedString::from(text.to_string())))
            })
            .into_any_element()
    }

    fn footer(&self, footer: &Footer, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, danger) = (theme.muted_foreground, theme.danger);
        let reply = footer.reply.clone();
        let copy = (!reply.is_empty()).then(|| {
            let copy = move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                cx.write_to_clipboard(ClipboardItem::new_string(reply.clone()));
            };
            let button = Button::new("copy").label("Copy").ghost().xsmall();
            button.accessibility_label("Copy the reply").on_click(copy)
        });
        let problem = footer.problem.clone().map(|problem| {
            let color = if footer.is_error { danger } else { muted };
            div().text_color(color).child(problem)
        });
        let of = footer.turn.clone();
        let ask = cx.listener(move |_, _, _, cx| cx.emit(RowEvent::AskRestore(of.clone())));
        let restore = Button::new("restore")
            .label("Restore files")
            .ghost()
            .xsmall();
        // A conversation has many turns. The name of a button says which one it is
        // for, with the start of the reply.
        let words: Vec<&str> = footer.reply.split_whitespace().collect();
        let which: String = words.join(" ").chars().take(40).collect();
        let restore = restore.accessibility_label(format!("Put the files back to before: {which}"));
        let restore = restore.on_click(ask);
        let restoring = self.restore_part(&footer.turn, cx);
        // Not for a turn that failed or stopped: there is nothing to go on from.
        let fork = footer.problem.is_none().then(|| {
            let seq = footer.seq;
            let fork = cx.listener(move |_, _, _, cx| cx.emit(RowEvent::Fork(seq)));
            let button = Button::new("fork").label("Fork").ghost().xsmall();
            let button =
                button.accessibility_label(format!("Fork the conversation after: {which}"));
            button.on_click(fork)
        });
        let review = self.changed.filter(|files| *files > 0).map(|files| {
            let label = match files {
                1 => "1 file changed".to_string(),
                n => format!("{n} files changed"),
            };
            let show = cx.listener(|_, _, _, cx| cx.emit(RowEvent::Review));
            let button = Button::new("review").ghost().xsmall();
            let button = button.accessibility_label(format!("Review changes, {label}"));
            button.label(label).on_click(show)
        });
        v_flex()
            .text_xs()
            .text_color(muted)
            .children(problem)
            .child(
                // The conversation can be narrow: the buttons go to the next line then.
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(footer_line(footer))
                    .children(copy)
                    .children(fork)
                    .child(restore)
                    // The last one: it comes a moment later, and the buttons before
                    // it must not move under the mouse then.
                    .children(review),
            )
            .children(restoring)
            .into_any_element()
    }
}

fn thought_title(seconds: Option<u64>) -> String {
    match seconds {
        Some(seconds) => format!("Thought for {}", duration(seconds)),
        None => "Thinking".to_string(),
    }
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
    match entry {
        Entry::User(text) => (Role::Article, format!("You: {text}")),
        Entry::Assistant(text) => (Role::Article, format!("Answer: {text}")),
        Entry::Thought { text, seconds } => (
            Role::Note,
            format!("{} {text}", thought_title(*seconds))
                .trim()
                .to_string(),
        ),
        Entry::Tool(tool) => {
            // The whole call only when there is something to decide.
            let about = match tool.state {
                ToolState::Asking { .. } => tool.arguments.clone(),
                _ => tool.headline(),
            };
            let label = format!("Tool {}, {} {about}", tool.name, tool.state_text());
            (Role::Group, label)
        }
        Entry::Reads(tools) => (Role::Group, reads_headline(tools)),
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
        let entry = self.entry.clone();
        if entry == Entry::Gone {
            return div().id("row");
        }
        let (role, label) = label(&entry);
        let row = div().id("row").role(role).aria_label(label);
        let row = row.w_full().px_4().py_1();
        match &entry {
            Entry::User(text) => {
                let said = text.clone();
                let copy = move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                    cx.write_to_clipboard(ClipboardItem::new_string(said.clone()));
                };
                let button = Button::new("copy").label("Copy").ghost().xsmall();
                let button = button.accessibility_label("Copy the message");
                row.child(
                    h_flex()
                        .items_start()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .p_3()
                                .rounded_md()
                                .bg(cx.theme().muted)
                                .child(SharedString::from(text.clone())),
                        )
                        .child(button.on_click(copy)),
                )
            }
            Entry::Assistant(_) => row.children(
                self.markdown
                    .as_ref()
                    .map(|s| TextView::new(s).selectable(true)),
            ),
            Entry::Thought { text, seconds } => row.child(self.thought(text, *seconds, cx)),
            Entry::Tool(tool) => row.child(self.tool(tool, window, cx)),
            Entry::Reads(tools) => row.child(self.reads(tools, cx)),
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
            Entry::Retry { error, wait_ms } => {
                let wait = duration(wait_ms.div_ceil(1000));
                let line = format!("The model call failed: {error}. Trying again in {wait}.");
                row.text_sm().text_color(cx.theme().warning).child(line)
            }
            Entry::Divider(text) => {
                let (border, muted) = (cx.theme().border, cx.theme().muted_foreground);
                let rule = || div().flex_1().h(px(1.)).bg(border);
                row.child(
                    h_flex()
                        .gap_2()
                        .text_xs()
                        .text_color(muted)
                        .child(rule())
                        .child(SharedString::from(text.clone()))
                        .child(rule()),
                )
            }
            Entry::Footer(footer) => row.child(self.footer(footer, cx)),
            Entry::Asked {
                question,
                ask,
                reply,
            } => row.child(self.question(question, ask, reply.as_ref(), window, cx)),
            Entry::Pictures(pictures) => {
                let small = pictures.iter().map(|picture| {
                    let source = picture.0.clone();
                    gpui::img(source)
                        .max_h(px(160.))
                        .max_w(px(240.))
                        .rounded(cx.theme().radius)
                });
                row.child(h_flex().flex_wrap().gap_2().children(small))
            }
            Entry::Gone => row,
        }
    }
}
