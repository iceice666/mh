use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use contract_agent::{AgentError, AgentService, Answer, MAX_PAGE, ModelId, SessionId, SessionItem};
use contract_ui::UiShell;
use gpui::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Role, StatefulInteractiveElement as _, Styled as _, Subscription,
    Task, Window, div, prelude::FluentBuilder as _,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Enter, Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use mh_core::Context as Plugin;
use tokio::sync::mpsc;
use ui_native_api::{Followed, follow, on_runtime};

use crate::row::{Row, RowEvent};
use crate::send::{Prompt, respond};
use crate::transcript::{Change, Transcript, readable};

/// How many events are applied before the next frame.
const BATCH: usize = 512;
/// How many directories of earlier sessions the menu offers.
const RECENT: usize = 10;

type Items = mpsc::Receiver<Followed<SessionItem, AgentError>>;

pub struct Chat {
    plugin: Plugin,
    agent: Arc<dyn AgentService>,
    shell: Arc<dyn UiShell>,
    /// `None` is a new session.
    session: Option<SessionId>,
    transcript: Transcript,
    rows: Vec<Entity<Row>>,
    scroller: Entity<MessageScrollerState>,
    input: Entity<TextareaState>,
    /// What the user has typed in the sessions that are not on the screen.
    drafts: HashMap<Option<SessionId>, String>,
    /// The last prompt that did not arrive, or that is on its way.
    prompt: Option<Prompt>,
    is_sending: bool,
    /// Why something did not work.
    error: Option<String>,
    models: Vec<ModelId>,
    /// The model for a new session.
    new_model: Option<ModelId>,
    /// The working directory for a new session. Empty is the default of the agent.
    directory: Entity<InputState>,
    /// The directories of the last sessions, on the machine of the agent.
    recent: Vec<String>,
    /// Reads the events of the session. It ends when it is replaced.
    _follow: Option<Task<()>>,
    _switch: Task<()>,
    _models: Task<()>,
    _recent: Task<()>,
    _inputs: [Subscription; 2],
}

impl Chat {
    pub fn new(
        plugin: Plugin,
        agent: Arc<dyn AgentService>,
        shell: Arc<dyn UiShell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx)
                .placeholder("Ask for something")
                .submit_on_enter(true);
            input.set_auto_grow(3, 12, cx);
            input
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        let on_input = cx.subscribe_in(&input, window, |chat, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                chat.send(window, cx);
            }
        });
        let directory = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Directory, like ~/code/project. Empty for the default")
        });
        let on_directory = cx.subscribe_in(&directory, window, |chat, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                chat.input.update(cx, |input, cx| input.focus(window, cx));
            }
        });
        let mut session = shell.session();
        let switch = cx.spawn_in(window, async move |chat, cx| {
            loop {
                let id = session.borrow_and_update().clone();
                if chat
                    .update_in(cx, |chat, window, cx| chat.show(id, window, cx))
                    .is_err()
                    || session.changed().await.is_err()
                {
                    return;
                }
            }
        });
        Self {
            plugin,
            agent,
            shell,
            session: None,
            transcript: Transcript::default(),
            rows: Vec::new(),
            scroller: cx.new(|cx| MessageScrollerState::new(0, cx)),
            input,
            drafts: HashMap::new(),
            prompt: None,
            is_sending: false,
            error: None,
            models: Vec::new(),
            new_model: None,
            directory,
            recent: Vec::new(),
            _follow: None,
            _switch: switch,
            _models: Task::ready(()),
            _recent: Task::ready(()),
            _inputs: [on_input, on_directory],
        }
    }

    /// Shows another session. The text of the input stays with its session.
    fn show(&mut self, session: Option<SessionId>, window: &mut Window, cx: &mut Context<Self>) {
        self.load_models(cx);
        if session.is_none() {
            self.load_recent(cx);
        }
        if session == self.session {
            return;
        }
        let new = self.drafts.remove(&session).unwrap_or_default();
        let old = self.input.update(cx, |input, cx| {
            let old = input.value().to_string();
            input.set_value(new, window, cx);
            input.focus(window, cx);
            old
        });
        if !old.is_empty() {
            self.drafts.insert(self.session.take(), old);
        }
        self.session = session;
        self.error = None;
        self.clear(cx);
        self._follow = self.session.clone().map(|session| {
            let agent = self.agent.clone();
            let items = follow(&self.plugin, move || {
                let (agent, session) = (agent.clone(), session.clone());
                async move { agent.subscribe(session, None).await }
            });
            cx.spawn(async move |chat, cx| read(items, chat, cx).await)
        });
        cx.notify();
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        self.transcript = Transcript::default();
        self.rows.clear();
        self.scroller.update(cx, |state, cx| state.reset(0, cx));
    }

    fn apply(&mut self, item: Followed<SessionItem, AgentError>, cx: &mut Context<Self>) {
        match item {
            Followed::Start => {
                self.error = None;
                self.clear(cx);
            }
            Followed::Failed(error) => self.error = Some(error.to_string()),
            Followed::Item(item) => {
                for change in self.transcript.apply(item) {
                    self.change(change, cx);
                }
            }
        }
        cx.notify();
    }

    fn change(&mut self, change: Change, cx: &mut Context<Self>) {
        let entries = self.transcript.entries();
        match change {
            Change::Cleared => {
                self.rows.clear();
                self.scroller.update(cx, |state, cx| state.reset(0, cx));
            }
            Change::New => {
                // Several changes of one event: the entry can be complete by now.
                let entry = entries[self.rows.len()].clone();
                let row = cx.new(|cx| Row::new(entry, cx));
                cx.subscribe(&row, Self::on_row).detach();
                self.rows.push(row);
                self.scroller.update(cx, |state, cx| state.append(1, cx));
            }
            Change::Changed(at) => {
                // It comes after the change that made the row.
                let entry = entries[at].clone();
                self.rows[at].update(cx, |row, cx| row.set(entry, cx));
                self.scroller
                    .update(cx, |state, cx| state.remeasure_items(at..at + 1, cx));
            }
        }
    }

    fn on_row(&mut self, row: Entity<Row>, event: &RowEvent, cx: &mut Context<Self>) {
        match event {
            RowEvent::Show(session) => self.shell.show_session(Some(session.clone())),
            RowEvent::Resized => {
                if let Some(at) = self.rows.iter().position(|other| *other == row) {
                    self.scroller
                        .update(cx, |state, cx| state.remeasure_items(at..at + 1, cx));
                }
            }
            RowEvent::Answer(approval, answer) => self.answer(approval.clone(), answer.clone()),
        }
    }

    fn answer(&self, approval: contract_agent::ApprovalId, answer: Answer) {
        let Some(session) = self.session.clone() else {
            return;
        };
        let (agent, shell) = (self.agent.clone(), self.shell.clone());
        // It goes on when the user looks at another session.
        drop(on_runtime(&self.plugin, async move {
            let result = respond(&*agent, session, approval, answer).await;
            if let Err(error) = result {
                shell.notify(format!("The answer was not taken: {error}"));
            }
        }));
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        if text.trim().is_empty() || self.is_sending || self.transcript.turn.is_some() {
            return;
        }
        let cwd = self.directory.read(cx).value().trim().to_string();
        let cwd = (!cwd.is_empty()).then(|| PathBuf::from(cwd));
        let new = Prompt::new(self.session.clone(), self.new_model.clone(), cwd, text);
        let prompt = match self.prompt.take() {
            Some(old) if old.is_same(&new) => old,
            _ => new,
        };
        self.prompt = Some(prompt.clone());
        self.is_sending = true;
        self.error = None;
        let (agent, from) = (self.agent.clone(), prompt.session.clone());
        let sent = on_runtime(&self.plugin, async move { prompt.send(&*agent).await });
        cx.spawn_in(window, async move |chat, cx| {
            let Ok((session, error)) = sent.await else {
                return;
            };
            let _ = chat.update_in(cx, |chat, window, cx| {
                chat.sent(from, session, error, window, cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// A prompt that was sent from the session `from` has an answer.
    fn sent(
        &mut self,
        from: Option<SessionId>,
        session: Option<SessionId>,
        error: Option<AgentError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.is_sending = false;
        let Some(prompt) = self.prompt.clone() else {
            return;
        };
        let is_shown = self.session == from;
        if error.is_none() {
            self.prompt = None;
            // The user can have gone on typing, or can look at another session.
            if is_shown {
                self.input.update(cx, |input, cx| {
                    if input.value() == prompt.text {
                        input.set_value("", window, cx);
                    }
                });
            } else if self.drafts.get(&from) == Some(&prompt.text) {
                self.drafts.remove(&from);
            }
        }
        if from.is_none()
            && let Some(session) = session.clone()
        {
            if error.is_some() {
                // The session is there, but it did not get the text.
                self.prompt = None;
                self.drafts.insert(Some(session.clone()), prompt.text);
                if is_shown {
                    let clear = |input: &mut TextareaState, cx: &mut Context<_>| {
                        input.set_value("", window, cx);
                    };
                    self.input.update(cx, clear);
                }
            }
            if is_shown {
                self.shell.show_session(Some(session));
            }
        }
        if let Some(error) = error {
            let text = format!("The message was not sent: {error}");
            // The window goes to a session that was just made, and that clears the error.
            match is_shown && (from.is_some() || session.is_none()) {
                true => self.error = Some(text),
                false => self.shell.notify(text),
            }
        }
        cx.notify();
    }

    fn stop(&mut self) {
        if let Some(turn) = self.transcript.turn.clone() {
            let (agent, shell) = (self.agent.clone(), self.shell.clone());
            drop(on_runtime(&self.plugin, async move {
                if let Err(error) = agent.cancel(turn).await {
                    shell.notify(format!("The turn was not stopped: {error}"));
                }
            }));
        }
    }

    fn load_models(&mut self, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        let models = on_runtime(&self.plugin, async move { agent.list_models().await });
        self._models = cx.spawn(async move |chat, cx| {
            if let Ok(Ok(models)) = models.await {
                let _ = chat.update(cx, |chat, cx| {
                    chat.models = models.into_iter().map(|model| model.id).collect();
                    cx.notify();
                });
            }
        });
    }

    fn load_recent(&mut self, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        let page = on_runtime(&self.plugin, async move {
            agent.list_sessions(None, MAX_PAGE).await
        });
        self._recent = cx.spawn(async move |chat, cx| {
            // Without the list, the user can still type a path.
            if let Ok(Ok(page)) = page.await {
                let mut recent: Vec<String> = Vec::new();
                for session in page.sessions {
                    let cwd = session.cwd.to_string_lossy().into_owned();
                    if recent.len() < RECENT && !recent.contains(&cwd) {
                        recent.push(cwd);
                    }
                }
                let _ = chat.update(cx, |chat, cx| {
                    chat.recent = recent;
                    cx.notify();
                });
            }
        });
    }

    /// Where the agent works: a choice for a new session, a fact for the others.
    fn directory(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.session.is_some() {
            let cwd = self.transcript.cwd.as_ref()?;
            let cwd = readable(&cwd.to_string_lossy());
            let line = div()
                .id("directory")
                .role(Role::Label)
                .aria_label(format!("Directory {cwd}"));
            let color = cx.theme().muted_foreground;
            let line = line.min_w_0().truncate().text_sm().text_color(color);
            return Some(line.child(cwd).into_any_element());
        }
        let (directory, recent) = (self.directory.clone(), self.recent.clone());
        let button = Button::new("recent").label("Recent").ghost().small();
        let menu = button.disabled(recent.is_empty());
        let menu = menu.dropdown_menu(move |menu, _, _| {
            let mut menu = menu.scrollable(true);
            for cwd in &recent {
                let (directory, new) = (directory.clone(), cwd.clone());
                let item = PopupMenuItem::new(readable(cwd));
                menu = menu.item(item.on_click(move |_, window, cx| {
                    directory.update(cx, |input, cx| input.set_value(new.clone(), window, cx));
                }));
            }
            menu
        });
        let input = Input::new(&self.directory).small().aria_label("Directory");
        let row = h_flex().gap_2().child(div().flex_1().child(input));
        Some(row.child(menu).into_any_element())
    }

    fn set_model(&mut self, model: Option<ModelId>, cx: &mut Context<Self>) {
        match self.session.clone() {
            None => self.new_model = model,
            Some(session) => {
                let (agent, shell) = (self.agent.clone(), self.shell.clone());
                drop(on_runtime(&self.plugin, async move {
                    if let Err(error) = agent.set_model(session, model).await {
                        shell.notify(format!("The model was not changed: {error}"));
                    }
                }));
            }
        }
        cx.notify();
    }

    fn model_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = match self.session {
            None => self.new_model.clone(),
            Some(_) => self.transcript.model.clone(),
        };
        let label = |model: &Option<ModelId>| match model {
            Some(model) => model.to_string(),
            None => "Default model".to_string(),
        };
        let mut models: Vec<Option<ModelId>> = vec![None];
        models.extend(self.models.iter().cloned().map(Some));
        let chat = cx.weak_entity();
        let button = Button::new("model").label(label(&current)).ghost().small();
        let menu = button.dropdown_menu(move |menu, _, _| {
            let mut menu = menu.scrollable(true);
            for model in &models {
                let (chat, new) = (chat.clone(), model.clone());
                let item = PopupMenuItem::new(label(model)).checked(*model == current);
                menu = menu.item(item.on_click(move |_, _, cx| {
                    let new = new.clone();
                    let _ = chat.update(cx, |chat, cx| chat.set_model(new, cx));
                }));
            }
            menu
        });
        menu.into_any_element()
    }
}

/// Applies the events until the view shows another session.
async fn read(mut items: Items, chat: gpui::WeakEntity<Chat>, cx: &mut gpui::AsyncApp) {
    let mut batch = Vec::new();
    while items.recv_many(&mut batch, BATCH).await > 0 {
        let applied = chat.update(cx, |chat, cx| {
            for item in batch.drain(..) {
                chat.apply(item, cx);
            }
        });
        if applied.is_err() {
            return;
        }
    }
}

impl Render for Chat {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = RefCell::new(cx.processor(|chat: &mut Self, at: usize, _, _| {
            div()
                .children(chat.rows.get(at).cloned())
                .into_any_element()
        }));
        let list = MessageScroller::new("chat", self.scroller.clone(), move |at, window, cx| {
            (rows.borrow_mut())(at, window, cx)
        });
        let is_running = self.transcript.turn.is_some();
        let button = match is_running {
            true => {
                let stop = cx.listener(|chat: &mut Self, _, _, _| chat.stop());
                Button::new("stop")
                    .label("Stop")
                    .danger()
                    .small()
                    .on_click(stop)
            }
            false => {
                let send = cx.listener(|chat: &mut Self, _, window, cx| chat.send(window, cx));
                let button = Button::new("send").label("Send").primary().small();
                button.disabled(self.is_sending).on_click(send)
            }
        };
        let error = self.error.clone();
        let is_loading = self.session.is_some() && !self.transcript.is_complete;
        let theme = cx.theme();
        let (border, danger, muted) = (theme.border, theme.danger, theme.muted_foreground);
        v_flex()
            .size_full()
            .child(div().flex_1().min_h_0().child(list.size_full()))
            .when(is_loading && error.is_none(), |all| {
                all.child(div().px_4().text_sm().text_color(muted).child("Loading"))
            })
            .when_some(error, |all, error| {
                let line = div()
                    .id("error")
                    .role(Role::Alert)
                    .aria_label(error.clone());
                all.child(line.px_4().text_sm().text_color(danger).child(error))
            })
            .child(
                v_flex()
                    .p_3()
                    .gap_2()
                    .border_t_1()
                    .border_color(border)
                    .children(self.directory(cx))
                    .child(
                        // The input passes Enter on after it told about it, and then it
                        // would also become a new line.
                        div()
                            .on_action(|_: &Enter, _, _| {})
                            .child(Textarea::new(&self.input).aria_label("Message")),
                    )
                    .child(
                        h_flex()
                            .justify_between()
                            .child(self.model_menu(cx))
                            .child(button),
                    ),
            )
    }
}
