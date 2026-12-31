use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use contract_agent::{
    AgentError, AgentService, Answer, Effort, Image, MAX_INPUT_BYTES, Mode, ModelId, ModelInfo,
    QueueKind, RequestKey, Seq, SessionEvent, SessionId, SessionItem, TurnId, UnqueueReason,
    WhenBusy,
};
use contract_ui::{Insert, Prefs, UiShell, WhileBusy};
use contract_workspace::{RestorePoint, Scope, WorkspaceService};
use gpui::{
    AnyElement, AppContext as _, ClipboardEntry, ClipboardItem, Context, Entity, ExternalPaths,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Role,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{
    Enter, InputEvent, MoveDown, MoveUp, Position, Textarea, TextareaState,
};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use mh_core::Context as Plugin;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use ui_native_api::{Followed, follow, on_runtime};

use crate::choice::{Choice, Choices};
use crate::directory::{Directory, Done};
use crate::row::{Row, RowEvent};
use crate::send::{Prompt, Start, answer, respond};
use crate::transcript::{Change, Returned, Transcript, Waiting, readable, tokens};
use crate::tree::Tree;

/// How many events are applied before the next frame.
const BATCH: usize = 512;

/// The key of the drafts in the state of the window.
const DRAFTS: &str = "chat.drafts";
/// The view of `ui-review`, by its name: this plugin does not know whether it is there.
const REVIEW: &str = "review";
/// How many files the list after an `@` has.
const MAX_FOUND: u32 = 8;
/// The name of a new session in the drafts.
const NEW: &str = "";

type Items = mpsc::Receiver<Followed<SessionItem, AgentError>>;

/// What the user has typed and not sent, for each session.
#[derive(Default, Serialize, Deserialize)]
#[serde(transparent)]
struct Drafts(HashMap<String, String>);

/// What follows when an input that this window took out of the queue is out.
enum After {
    /// The text goes back to the input.
    Edit,
    /// It is sent again in the other way.
    Resend(WhenBusy),
}

pub struct Chat {
    plugin: Plugin,
    agent: Arc<dyn AgentService>,
    files: Arc<dyn WorkspaceService>,
    shell: Arc<dyn UiShell>,
    /// `None` is a new session.
    session: Option<SessionId>,
    transcript: Transcript,
    rows: Vec<Entity<Row>>,
    scroller: Entity<MessageScrollerState>,
    input: Entity<TextareaState>,
    /// What the user has typed in the sessions that are not on the screen.
    drafts: HashMap<Option<SessionId>, String>,
    /// The pictures that go with the next message of each session. They are not kept
    /// between two starts of the window: they are too large for its state.
    pictures: HashMap<Option<SessionId>, Vec<Image>>,
    /// The last prompt that did not arrive, or that is on its way.
    prompt: Option<Prompt>,
    is_sending: bool,
    /// Why something did not work.
    error: Option<String>,
    models: Vec<ModelInfo>,
    /// What a new session starts with.
    choices: Choices,
    choice: Choice,
    prefs: Prefs,
    /// The keys of the inputs that this window sent, and that can wait in a queue.
    mine: HashSet<RequestKey>,
    after: HashMap<RequestKey, After>,
    /// The message of before that the input shows: its place in what was sent, and
    /// the text, to see that the user did not change it.
    recalled: Option<(usize, String)>,
    /// The working directory for a new session.
    directory: Entity<Directory>,
    /// The worktree for a new session.
    tree: Entity<Tree>,
    /// The files that fit to what the user types after an `@`.
    found: Vec<PathBuf>,
    /// The number of the newest search. Answers to older ones are dropped.
    search: u64,
    /// The last turn that ended in the part of the conversation that was there
    /// before. Its row gets the number of the files that it changed.
    ended: Option<TurnId>,
    /// The message that the user wants to see, until its session is all there.
    wanted: Option<(SessionId, Seq)>,
    /// Reads the events of the session. It ends when it is replaced.
    _follow: Option<Task<()>>,
    /// The place that the drafts belong to.
    place: String,
    placed: watch::Receiver<String>,
    _tasks: [Task<()>; 6],
    _models: Task<()>,
    _inputs: [Subscription; 2],
}

/// The place after the last character of a text. A text that the window puts into the
/// input is something to go on with, so the cursor belongs there.
fn end_of(text: &str) -> Position {
    let line = text.matches('\n').count() as u32;
    let last = text.rsplit('\n').next().unwrap_or_default();
    Position::new(line, last.encode_utf16().count() as u32)
}

fn draft_name(session: &Option<SessionId>) -> String {
    session
        .as_ref()
        .map_or(NEW.to_string(), |id| id.to_string())
}

impl Chat {
    pub fn new(
        plugin: Plugin,
        agent: Arc<dyn AgentService>,
        files: Arc<dyn WorkspaceService>,
        shell: Arc<dyn UiShell>,
        choices: Choices,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let tree = {
            let (plugin, agent, files) = (plugin.clone(), agent.clone(), files.clone());
            cx.new(|_| Tree::new(plugin, agent, files))
        };
        let input = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx)
                .placeholder("Ask for something")
                .submit_on_enter(true);
            input.set_auto_grow(3, 12, cx);
            input
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        let on_input = cx.subscribe_in(&input, window, |chat, _, event, window, cx| match event {
            InputEvent::PressEnter {
                shift: false,
                secondary,
            } => {
                chat.submit(*secondary, window, cx);
            }
            InputEvent::Change => {
                chat.keep_draft(cx);
                chat.find(cx);
            }
            _ => {}
        });
        let directory = {
            let (plugin, agent) = (plugin.clone(), agent.clone());
            cx.new(|cx| Directory::new(plugin, agent, window, cx))
        };
        let on_directory = cx.subscribe_in(&directory, window, |chat, _, _: &Done, window, cx| {
            chat.input.update(cx, |input, cx| input.focus(window, cx));
            chat.look_for_branches(cx);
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
        let mut prefs = shell.prefs();
        let follow_prefs = cx.spawn(async move |chat, cx| {
            loop {
                let now = prefs.borrow_and_update().clone();
                let set = chat.update(cx, |chat: &mut Self, cx| {
                    chat.prefs = now;
                    cx.notify();
                });
                if set.is_err() || prefs.changed().await.is_err() {
                    return;
                }
            }
        });
        let mut chosen = choices.watch();
        let follow_choice = cx.spawn(async move |chat, cx| {
            loop {
                let now = chosen.borrow_and_update().clone();
                let set = chat.update(cx, |chat: &mut Self, cx| {
                    chat.choice = now;
                    cx.notify();
                });
                if set.is_err() || chosen.changed().await.is_err() {
                    return;
                }
            }
        });
        // What other plugins of the window give to the input.
        let mut inserts = shell.inserts();
        let take_inserts = cx.spawn_in(window, async move |chat, cx| {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                let (session, item) = match inserts.recv().await {
                    Ok(insert) => insert,
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => return,
                };
                let taken = chat.update_in(cx, |chat, window, cx| {
                    chat.insert(session, item, window, cx);
                });
                if taken.is_err() {
                    return;
                }
            }
        });
        // A message that another plugin of the window wants to show.
        let mut messages = shell.shown_messages();
        let take_messages = cx.spawn(async move |chat, cx| {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                let wanted = match messages.recv().await {
                    Ok(wanted) => wanted,
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => return,
                };
                let taken = chat.update(cx, |chat: &mut Self, cx| {
                    chat.wanted = Some(wanted);
                    chat.go_to_wanted(cx);
                });
                if taken.is_err() {
                    return;
                }
            }
        });
        // The server that the window shows changed: the drafts are others.
        let mut placed = shell.place();
        let follow_place = cx.spawn_in(window, async move |chat, cx| {
            while placed.changed().await.is_ok() {
                let moved = chat.update_in(cx, |chat, window, cx| chat.follow_place(window, cx));
                if moved.is_err() {
                    return;
                }
            }
        });
        let placed = shell.place();
        let place = placed.borrow().clone();
        let kept = drafts(&shell);
        Self {
            place,
            placed,
            plugin,
            agent,
            files,
            prefs: shell.prefs().borrow().clone(),
            shell,
            session: None,
            transcript: Transcript::default(),
            rows: Vec::new(),
            scroller: cx.new(|cx| MessageScrollerState::new(0, cx)),
            input,
            drafts: kept,
            pictures: HashMap::new(),
            prompt: None,
            is_sending: false,
            error: None,
            models: Vec::new(),
            choice: choices.get(),
            choices,
            mine: HashSet::new(),
            after: HashMap::new(),
            recalled: None,
            directory,
            tree,
            found: Vec::new(),
            search: 0,
            ended: None,
            wanted: None,
            _follow: None,
            _tasks: [
                switch,
                follow_prefs,
                follow_choice,
                take_inserts,
                take_messages,
                follow_place,
            ],
            _models: Task::ready(()),
            _inputs: [on_input, on_directory],
        }
    }

    /// The window shows another server: the drafts that were kept for it take the
    /// place of the ones here, and there is no session yet. Before anything is
    /// written, so that the drafts of one server do not get to the other.
    fn follow_place(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let place = self.placed.borrow().clone();
        if place == self.place {
            return;
        }
        self.place = place;
        self.choices.load_again();
        self.drafts = drafts(&self.shell);
        let new = self.drafts.remove(&None).unwrap_or_default();
        self.input.update(cx, |input, cx| {
            let end = end_of(&new);
            input.set_value(new, window, cx);
            input.set_cursor_position(end, window, cx);
        });
        self.session = None;
        self._follow = None;
        (self.error, self.recalled) = (None, None);
        self.clear(cx);
        cx.notify();
    }

    /// Writes the drafts to the state of the window, with the one in the input.
    fn keep_draft(&mut self, cx: &mut Context<Self>) {
        // They belong to the server of before, which has them already.
        if *self.placed.borrow() != self.place {
            return;
        }
        let now = self.input.read(cx).value().to_string();
        // The user changed a message of before: it is a new text now.
        if self.recalled.as_ref().is_some_and(|(_, text)| *text != now) {
            self.recalled = None;
        }
        let mut all: HashMap<String, String> = HashMap::new();
        for (session, text) in &self.drafts {
            all.insert(draft_name(session), text.clone());
        }
        all.insert(draft_name(&self.session), now);
        all.retain(|_, text| !text.is_empty());
        if let Ok(kept) = serde_json::to_value(Drafts(all)) {
            self.shell.set_state(DRAFTS, kept);
        }
    }

    /// Shows another session. The text of the input stays with its session.
    fn show(&mut self, session: Option<SessionId>, window: &mut Window, cx: &mut Context<Self>) {
        self.follow_place(window, cx);
        self.load_models(cx);
        if session.is_none() {
            self.directory
                .update(cx, |directory, cx| directory.start(window, cx));
            self.look_for_branches(cx);
        }
        self.found.clear();
        // The user chose something else in the meantime.
        if self.wanted.as_ref().map(|(of, _)| of) != session.as_ref() {
            self.wanted = None;
        }
        if session == self.session && self._follow.is_some() == session.is_some() {
            // The user chose the session that is there: the next keys are for it.
            self.input.update(cx, |input, cx| input.focus(window, cx));
            return;
        }
        let old = self.input.read(cx).value().to_string();
        if session != self.session && !old.is_empty() {
            self.drafts.insert(self.session.clone(), old);
        }
        let new = self.drafts.remove(&session).unwrap_or_default();
        self.input.update(cx, |input, cx| {
            let end = end_of(&new);
            input.set_value(new, window, cx);
            input.set_cursor_position(end, window, cx);
        });
        self.session = session;
        self.error = None;
        self.recalled = None;
        self.clear(cx);
        self._follow = self.session.clone().map(|session| {
            let agent = self.agent.clone();
            let items = follow(&self.plugin, move || {
                let (agent, session) = (agent.clone(), session.clone());
                async move { agent.subscribe(session, None).await }
            });
            cx.spawn_in(window, async move |chat, cx| read(items, chat, cx).await)
        });
        self.keep_draft(cx);
        cx.notify();
    }

    /// The pictures of the next message of the session on the screen.
    fn waiting_pictures(&self) -> &[Image] {
        self.pictures.get(&self.session).map_or(&[], Vec::as_slice)
    }

    /// Puts pictures to the next message. One that is not a picture, or that makes
    /// the message too large, is left out, and the user hears why.
    fn add_pictures(&mut self, new: Vec<Image>, cx: &mut Context<Self>) {
        let mut size: usize = self.waiting_pictures().iter().map(|p| p.data.len()).sum();
        let mut taken = Vec::new();
        for mut image in new {
            let Some(kind) = image.kind() else {
                let why = "Only PNG, JPEG, GIF and WebP pictures can go to a model.";
                self.error = Some(why.to_string());
                continue;
            };
            size += image.data.len();
            if size > MAX_INPUT_BYTES {
                let why = "The pictures are too large for one message.";
                self.error = Some(why.to_string());
                break;
            }
            image.media_type = kind.to_string();
            taken.push(image);
        }
        if !taken.is_empty() {
            let pictures = self.pictures.entry(self.session.clone()).or_default();
            pictures.extend(taken);
        }
        cx.notify();
    }

    /// Takes the pictures of what the user pastes or drops. Returns whether there was
    /// one: a text goes to the input as always.
    fn take_clipboard(&mut self, item: &ClipboardItem, cx: &mut Context<Self>) -> bool {
        let mut found = Vec::new();
        for entry in item.entries() {
            match entry {
                ClipboardEntry::Image(image) => found.push(encoded(&image.bytes)),
                ClipboardEntry::ExternalPaths(paths) => found.extend(pictures_in(paths.paths())),
                _ => {}
            }
        }
        let has_any = !found.is_empty();
        self.add_pictures(found, cx);
        has_any
    }

    /// The pictures that wait for the next message, and why the model would not take
    /// them, before the user sends them.
    fn picture_chips(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let pictures = self.waiting_pictures();
        if pictures.is_empty() {
            return None;
        }
        let mut chips = Vec::new();
        for (at, picture) in pictures.iter().enumerate() {
            let n = at + 1;
            let kind = picture
                .media_type
                .trim_start_matches("image/")
                .to_uppercase();
            let size = picture.data.len() * 3 / 4 / 1024;
            let remove = cx.listener(move |chat: &mut Self, _, _, cx| {
                let session = chat.session.clone();
                if let Some(pictures) = chat.pictures.get_mut(&session)
                    && at < pictures.len()
                {
                    pictures.remove(at);
                }
                cx.notify();
            });
            let button = Button::new(("no-picture", at))
                .label("\u{d7}")
                .ghost()
                .xsmall();
            let button = button.accessibility_label(format!("Remove picture {n}"));
            let label = format!("Picture {n}: {kind}, {size} KB");
            let chip = h_flex().id(("picture", at)).role(Role::Note);
            let chip = chip.aria_label(label.clone()).gap_1().text_sm();
            chips.push(chip.child(label).child(button.on_click(remove)));
        }
        let (model, _, _) = self.settings();
        let taken = self.info(&model).map(|info| info.images.as_slice());
        let is_taken =
            |picture: &Image| taken.is_some_and(|taken| taken.contains(&picture.media_type));
        // The models can still be loading. Then nothing is known, and nothing is said.
        let problem = (!self.models.is_empty() && !pictures.iter().all(is_taken)).then(|| {
            let text = "The model of this session does not take these pictures. Choose \
                        another model, or take them out.";
            let line = div().id("no-pictures").role(Role::Alert).aria_label(text);
            line.text_sm().text_color(cx.theme().danger).child(text)
        });
        let all = v_flex().gap_1();
        let all = all.child(h_flex().flex_wrap().gap_2().children(chips));
        Some(all.children(problem).into_any_element())
    }

    /// Asks whether the directory of the new session is a repository, where the
    /// session can get a worktree of its own.
    fn look_for_branches(&mut self, cx: &mut Context<Self>) {
        let dir = self.directory.read(cx).value(cx);
        self.tree.update(cx, |tree, cx| tree.look(dir, cx));
    }

    /// Looks for the files that fit to what the user types after an `@`.
    fn find(&mut self, cx: &mut Context<Self>) {
        self.search += 1;
        let text = self.input.read(cx).value().to_string();
        // A file is in the directory of a session. A new one has none yet.
        let (Some(query), Some(session)) = (file_query(&text), self.session.clone()) else {
            if !self.found.is_empty() {
                self.found.clear();
                cx.notify();
            }
            return;
        };
        let (round, files, query) = (self.search, self.files.clone(), query.to_string());
        let found = on_runtime(&self.plugin, async move {
            files.find(session, query, MAX_FOUND).await
        });
        cx.spawn(async move |chat, cx| {
            // An error is the same as nothing: the user goes on typing.
            let found = found.await.ok().and_then(Result::ok).unwrap_or_default();
            let _ = chat.update(cx, |chat: &mut Self, cx| {
                if chat.search == round {
                    chat.found = found;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Puts the path of a file in the place of what the user typed after the `@`.
    fn pick(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        let Some(query) = file_query(&text) else {
            return;
        };
        let start = text.len() - query.len() - 1;
        let new = format!("{}{} ", &text[..start], path.display());
        self.found.clear();
        self.input.update(cx, |input, cx| {
            let end = end_of(&new);
            input.set_value(new, window, cx);
            input.set_cursor_position(end, window, cx);
            input.focus(window, cx);
        });
        self.keep_draft(cx);
        cx.notify();
    }

    /// The files to choose from, above the input.
    fn files_found(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.found.is_empty() {
            return None;
        }
        let mut buttons = Vec::new();
        for (at, path) in self.found.iter().enumerate() {
            let name = path.display().to_string();
            let of = path.clone();
            let pick = cx.listener(move |chat: &mut Self, _, window, cx| {
                chat.pick(&of, window, cx);
            });
            let button = Button::new(("found", at)).label(name.clone());
            let button = button.ghost().xsmall().justify_start();
            buttons.push(
                button
                    .accessibility_label(format!("File {name}"))
                    .on_click(pick),
            );
        }
        let list = v_flex().id("files-found").role(Role::Group);
        let list = list.aria_label("Files that fit").w_full();
        Some(list.children(buttons).into_any_element())
    }

    /// Asks how many files a turn changed, for the row at its end.
    fn count_changes(&mut self, turn: TurnId, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        let is_end = |row: &&Entity<Row>| row.read(cx).is_footer();
        let Some(row) = self.rows.iter().rev().find(is_end).cloned() else {
            return;
        };
        let files = self.files.clone();
        let changes = on_runtime(&self.plugin, async move {
            files.changes(session, Scope::Turn(turn)).await
        });
        cx.spawn(async move |_, cx| {
            // Without an answer the row says nothing about files.
            if let Ok(Ok(changes)) = changes.await {
                row.update(cx, |row, cx| row.set_changed(changes.len(), cx));
            }
        })
        .detach();
    }

    /// Brings the message that the user asked for into view, as soon as the whole
    /// conversation is there: before that, new rows would move it away again.
    fn go_to_wanted(&mut self, cx: &mut Context<Self>) {
        let is_here = |(session, _): &(SessionId, Seq)| self.session.as_ref() == Some(session);
        if !self.transcript.is_complete || !self.wanted.as_ref().is_some_and(is_here) {
            return;
        }
        let Some((_, seq)) = self.wanted.take() else {
            return;
        };
        if let Some(at) = self.transcript.message(seq) {
            self.scroller
                .update(cx, |state, cx| state.scroll_to_item(at, cx));
            cx.notify();
        }
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        self.ended = None;
        self.transcript = Transcript::default();
        self.rows.clear();
        self.scroller.update(cx, |state, cx| state.reset(0, cx));
    }

    fn apply(
        &mut self,
        item: Followed<SessionItem, AgentError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match item {
            Followed::Start => {
                self.error = None;
                self.clear(cx);
            }
            // It was deleted while nobody told this window, for example while the
            // connection was down.
            Followed::Failed(AgentError::NotFound(_)) => {
                self.shell
                    .notify("This session does not exist any more.".to_string());
                self.shell.show_session(None);
            }
            Followed::Failed(error) => self.error = Some(error.to_string()),
            Followed::Item(item) => {
                let was_complete = self.transcript.is_complete;
                if let SessionItem::Durable { event, .. } = &item
                    && let SessionEvent::TurnEnded { turn, .. } = event
                {
                    self.ended = Some(turn.clone());
                }
                for change in self.transcript.apply(item) {
                    self.change(change, window, cx);
                }
                // A question that was there before the user came still waits: it gets
                // the keys now, like one that arrives later.
                let is_typing = !self.input.read(cx).value().is_empty();
                if !was_complete && self.transcript.is_complete && !is_typing {
                    let asks = |row: &&Entity<Row>| row.read(cx).asks();
                    if let Some(row) = self.rows.iter().rev().find(asks).cloned() {
                        row.update(cx, |row, cx| row.take_keys(cx));
                    }
                }
                // Only the last turn of what was there before, and each one that
                // ends while the user looks.
                if self.transcript.is_complete
                    && let Some(turn) = self.ended.take()
                {
                    self.count_changes(turn, cx);
                }
                let returned = std::mem::take(&mut self.transcript.returned);
                for back in returned {
                    self.came_back(back, window, cx);
                }
                self.go_to_wanted(cx);
            }
        }
        cx.notify();
    }

    fn change(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self.transcript.entries();
        let at = match change {
            Change::Cleared => {
                self.rows.clear();
                self.scroller.update(cx, |state, cx| state.reset(0, cx));
                return;
            }
            Change::New => {
                // Several changes of one event: the entry can be complete by now.
                let entry = entries[self.rows.len()].clone();
                let row = cx.new(|cx| Row::new(entry, cx));
                cx.subscribe_in(&row, window, Self::on_row).detach();
                self.rows.push(row);
                self.scroller.update(cx, |state, cx| state.append(1, cx));
                self.rows.len() - 1
            }
            Change::Changed(at) => {
                // It comes after the change that made the row.
                let entry = entries[at].clone();
                self.rows[at].update(cx, |row, cx| row.set(entry, cx));
                self.scroller
                    .update(cx, |state, cx| state.remeasure_items(at..at + 1, cx));
                at
            }
        };
        // A question gets the keys, so that Enter and Escape answer it. Not while the
        // user types: a key for the text must not become an answer.
        let is_typing = !self.input.read(cx).value().is_empty();
        if self.transcript.is_complete && !is_typing && self.rows[at].read(cx).asks() {
            self.rows[at].update(cx, |row, cx| row.take_keys(cx));
        }
    }

    fn on_row(
        &mut self,
        row: &Entity<Row>,
        event: &RowEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            RowEvent::Show(session) => self.shell.show_session(Some(session.clone())),
            RowEvent::Review => self.shell.reveal(REVIEW),
            RowEvent::Fork(seq) => self.fork(*seq, cx),
            RowEvent::AskRestore(turn) => {
                let scope = Scope::SinceTurn(turn.clone());
                self.with_files(row, cx, move |files, session| async move {
                    let changes = files.changes(session, scope).await?;
                    let paths = changes
                        .iter()
                        .map(|change| change.path.display().to_string());
                    Ok(Shown::Files(paths.collect()))
                });
            }
            RowEvent::Restore(turn) => {
                let to = RestorePoint::BeforeTurn(turn.clone());
                self.with_files(row, cx, move |files, session| async move {
                    Ok(Shown::Restored(Some(files.restore(session, to).await?)))
                });
            }
            RowEvent::UndoRestore(saved) => {
                let to = RestorePoint::Snapshot(saved.clone());
                self.with_files(row, cx, move |files, session| async move {
                    files.restore(session, to).await?;
                    Ok(Shown::Restored(None))
                });
            }
            RowEvent::Reply(question, reply) => {
                self.reply(question.clone(), reply.clone());
                // The field of the question had the keys. They go back to the text.
                self.input.update(cx, |input, cx| input.focus(window, cx));
            }
            RowEvent::Resized => {
                if let Some(at) = self.rows.iter().position(|other| other == row) {
                    self.scroller
                        .update(cx, |state, cx| state.remeasure_items(at..at + 1, cx));
                }
            }
            RowEvent::Answer(approval, answer) => {
                self.answer(approval.clone(), answer.clone());
                // The question had the keys. They go back to the text.
                self.input.update(cx, |input, cx| input.focus(window, cx));
            }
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

    /// Asks the workspace of the agent about the files of a turn, and gives the row
    /// what it shows then.
    fn with_files<F>(
        &mut self,
        row: &Entity<Row>,
        cx: &mut Context<Self>,
        call: impl FnOnce(Arc<dyn WorkspaceService>, SessionId) -> F,
    ) where
        F: Future<Output = Result<Shown, contract_workspace::WorkspaceError>> + Send + 'static,
    {
        let Some(session) = self.session.clone() else {
            return;
        };
        let answer = on_runtime(&self.plugin, call(self.files.clone(), session));
        let row = row.clone();
        cx.spawn(async move |chat, cx| {
            let Ok(answer) = answer.await else {
                return;
            };
            match answer {
                Ok(Shown::Files(files)) => row.update(cx, |row, cx| row.ask_restore(files, cx)),
                Ok(Shown::Restored(saved)) => row.update(cx, |row, cx| row.restored(saved, cx)),
                Err(error) => {
                    let _ = chat.update(cx, |chat: &mut Self, cx| {
                        chat.error = Some(format!("The files were not changed: {error}"));
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    /// Makes a copy of the conversation up to the end of a turn, and shows it. The
    /// first one stays as it is.
    fn fork(&mut self, at: contract_agent::Seq, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        let agent = self.agent.clone();
        let key = RequestKey(uuid::Uuid::new_v4().to_string());
        let made = on_runtime(&self.plugin, async move {
            agent.fork_session(session, at, key).await
        });
        cx.spawn(async move |chat, cx| {
            let Ok(made) = made.await else {
                return;
            };
            let _ = chat.update(cx, |chat: &mut Self, cx| {
                match made {
                    Ok(copy) => chat.shell.show_session(Some(copy)),
                    Err(error) => chat.error = Some(format!("No copy was made: {error}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Sends what the user says to a question of the agent.
    fn reply(&self, question: contract_agent::QuestionId, reply: contract_agent::Reply) {
        let Some(session) = self.session.clone() else {
            return;
        };
        let (agent, shell) = (self.agent.clone(), self.shell.clone());
        // It goes on when the user looks at another session.
        drop(on_runtime(&self.plugin, async move {
            let result = answer(&*agent, session, question, reply).await;
            if let Err(error) = result {
                shell.notify(format!("The answer was not taken: {error}"));
            }
        }));
    }

    /// Puts a text at the end of what is in the input.
    fn append(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            let now = input.value().to_string();
            let joined = match now.trim().is_empty() {
                true => text.to_string(),
                false => format!("{now}\n{text}"),
            };
            let end = end_of(&joined);
            input.set_value(joined, window, cx);
            input.set_cursor_position(end, window, cx);
        });
        self.keep_draft(cx);
    }

    /// An input left the queue without a turn.
    fn came_back(&mut self, back: Returned, window: &mut Window, cx: &mut Context<Self>) {
        let is_mine = self.mine.remove(&back.key);
        match (back.reason, self.after.remove(&back.key)) {
            (UnqueueReason::User, Some(After::Resend(busy))) => {
                self.send_text(back.text, back.images, busy, window, cx);
            }
            // The message is the user's again, with its pictures. After a turn that
            // stopped, the user decides whether to send it again.
            (UnqueueReason::User, Some(After::Edit)) | (UnqueueReason::TurnStopped, _)
                if is_mine || back.reason == UnqueueReason::User =>
            {
                self.append(&back.text, window, cx);
                self.add_pictures(back.images, cx);
            }
            _ => {}
        }
    }

    fn insert(
        &mut self,
        session: Option<SessionId>,
        item: Insert,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = match item {
            Insert::Text(text) => text,
            Insert::File(path) => path.to_string_lossy().into_owned(),
            Insert::Comment { path, lines, text } => {
                format!("{}:{}-{}: {text}", path.display(), lines.0, lines.1)
            }
        };
        match session == self.session {
            true => self.append(&text, window, cx),
            false => {
                let draft = self.drafts.entry(session).or_default();
                if !draft.is_empty() {
                    draft.push('\n');
                }
                draft.push_str(&text);
                self.keep_draft(cx);
            }
        }
    }

    /// Enter in the input. With the other key, a message for a running turn goes the
    /// other way than the settings say.
    fn submit(&mut self, other: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        let wants = match (self.prefs.general.enter_while_busy, other) {
            (WhileBusy::Queue, false) | (WhileBusy::Steer, true) => WhenBusy::Queue,
            (WhileBusy::Steer, false) | (WhileBusy::Queue, true) => WhenBusy::Steer,
        };
        let images = self.pictures.get(&self.session).cloned();
        self.send_text(text, images.unwrap_or_default(), wants, window, cx);
    }

    fn send_text(
        &mut self,
        text: String,
        images: Vec<Image>,
        busy: WhenBusy,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A picture alone is a message too.
        if (text.trim().is_empty() && images.is_empty()) || self.is_sending {
            return;
        }
        let start = Start {
            model: self.choice.model.clone(),
            effort: self.choice.effort.clone(),
            mode: self.choice.mode,
            cwd: self.directory.read(cx).value(cx),
            worktree: self.tree.read(cx).value(),
        };
        let start = if self.session.is_some() {
            Start::default()
        } else {
            start
        };
        let new = Prompt::new(self.session.clone(), start, text, images, busy);
        let prompt = match self.prompt.take() {
            Some(old) if old.is_same(&new) => old,
            _ => new,
        };
        self.prompt = Some(prompt.clone());
        // Before the answer: the event of the queue can be here first.
        self.mine.insert(prompt.key.clone());
        self.is_sending = true;
        self.error = None;
        let (agent, from) = (self.agent.clone(), prompt.session.clone());
        let files = self.files.clone();
        let sent = on_runtime(
            &self.plugin,
            async move { prompt.send(&*agent, &*files).await },
        );
        cx.spawn_in(window, async move |chat, cx| {
            let Ok((session, result)) = sent.await else {
                return;
            };
            let _ = chat.update_in(cx, |chat, window, cx| {
                chat.sent(from, session, result.err(), window, cx);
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
            // The pictures went with it. Others that came meanwhile stay.
            if self.pictures.get(&from) == Some(&prompt.images) {
                self.pictures.remove(&from);
            }
        } else {
            self.mine.remove(&prompt.key);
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
        self.keep_draft(cx);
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

    /// Takes an input out of the queue, and then does `after` with it.
    fn unqueue(&mut self, waiting: &Waiting, after: Option<After>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        if let Some(after) = after {
            self.after.insert(waiting.key.clone(), after);
        }
        let (agent, shell, id) = (self.agent.clone(), self.shell.clone(), waiting.id.clone());
        drop(on_runtime(&self.plugin, async move {
            if let Err(error) = agent.unqueue(session, id).await {
                shell.notify(format!("The message is still in the queue: {error}"));
            }
        }));
    }

    /// Up and down in an empty input go through what was sent. In a text they move the
    /// cursor, as they always do. Returns whether the key was used here.
    fn recall(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let now = self.input.read(cx).value().to_string();
        let is_browsing = self.recalled.as_ref().is_some_and(|(_, text)| *text == now);
        if !(now.is_empty() || is_browsing) {
            return false;
        }
        let sent = &self.transcript.sent;
        let from = self.recalled.as_ref().map_or(sent.len(), |(at, _)| *at);
        let Some(to) = from.checked_add_signed(step) else {
            return true;
        };
        // One step after the newest message is the empty input again.
        let text = sent.get(to).cloned();
        if text.is_none() && self.recalled.is_none() {
            return false;
        }
        self.recalled = text.clone().map(|text| (to, text));
        let text = text.unwrap_or_default();
        self.input.update(cx, |input, cx| {
            let end = end_of(&text);
            input.set_value(text, window, cx);
            input.set_cursor_position(end, window, cx);
        });
        true
    }

    fn load_models(&mut self, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        let models = on_runtime(&self.plugin, async move { agent.list_models().await });
        self._models = cx.spawn(async move |chat, cx| {
            if let Ok(Ok(models)) = models.await {
                let _ = chat.update(cx, |chat, cx| {
                    chat.models = models;
                    cx.notify();
                });
            }
        });
    }

    /// Where the agent works: a choice for a new session, a fact for the others.
    fn directory(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if self.session.is_none() {
            return Some(self.directory.clone().into_any_element());
        }
        let cwd = self.transcript.cwd.as_ref()?;
        let cwd = readable(&cwd.to_string_lossy());
        let line = div()
            .id("directory")
            .role(Role::Label)
            .aria_label(format!("Directory {cwd}"));
        let color = cx.theme().muted_foreground;
        let line = line.min_w_0().truncate().text_sm().text_color(color);
        Some(line.child(cwd).into_any_element())
    }

    /// The model, the effort and the mode of the session on the screen, or of the next
    /// new one.
    fn settings(&self) -> (Option<ModelId>, Option<Effort>, Mode) {
        match self.session {
            None => (
                self.choice.model.clone(),
                self.choice.effort.clone(),
                self.choice.mode,
            ),
            Some(_) => {
                let of = &self.transcript;
                (of.model.clone(), of.effort.clone(), of.mode)
            }
        }
    }

    /// What the list of the models says about a model. `None` is the default one, which
    /// the window does not know.
    fn info(&self, model: &Option<ModelId>) -> Option<&ModelInfo> {
        let model = model.as_ref()?;
        self.models.iter().find(|info| info.id == *model)
    }

    fn set_model(
        &mut self,
        model: Option<ModelId>,
        effort: Option<Effort>,
        cx: &mut Context<Self>,
    ) {
        // A level that the new model does not have would be refused.
        let has = |info: &ModelInfo| effort.as_ref().is_some_and(|e| info.efforts.contains(e));
        let effort = effort
            .clone()
            .filter(|_| self.info(&model).is_some_and(has));
        self.choices.change(|choice| {
            choice.use_model(model.clone());
            choice.effort = effort.clone();
        });
        if let Some(session) = self.session.clone() {
            let (agent, shell) = (self.agent.clone(), self.shell.clone());
            drop(on_runtime(&self.plugin, async move {
                if let Err(error) = agent.set_model(session, model, effort).await {
                    shell.notify(format!("The model was not changed: {error}"));
                }
            }));
        }
        cx.notify();
    }

    fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        self.choices.change(|choice| choice.mode = mode);
        if let Some(session) = self.session.clone() {
            let (agent, shell) = (self.agent.clone(), self.shell.clone());
            drop(on_runtime(&self.plugin, async move {
                if let Err(error) = agent.set_mode(session, mode).await {
                    shell.notify(format!("The mode was not changed: {error}"));
                }
            }));
        }
        cx.notify();
    }

    fn model_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let (current, effort, _) = self.settings();
        let label = |model: &Option<ModelId>| match model {
            Some(model) => model.to_string(),
            None => "Default model".to_string(),
        };
        let hidden = &self.prefs.models.hidden;
        let is_shown = |model: &ModelId| {
            !hidden.contains(&model.to_string()) || Some(model) == current.as_ref()
        };
        let known = |model: &&ModelId| self.models.iter().any(|info| info.id == **model);
        let recent: Vec<ModelId> = self.choice.recent.iter().filter(known).cloned().collect();
        // By provider, in the order of the list.
        let mut groups: Vec<(String, Vec<ModelId>)> = Vec::new();
        for info in self.models.iter().filter(|info| is_shown(&info.id)) {
            let provider = info.id.provider.to_string();
            match groups.iter_mut().find(|(name, _)| *name == provider) {
                Some((_, models)) => models.push(info.id.clone()),
                None => groups.push((provider, vec![info.id.clone()])),
            }
        }
        let chat = cx.weak_entity();
        let button = Button::new("model").label(label(&current)).ghost().small();
        let menu = button.dropdown_menu(move |menu, _, _| {
            let item = |model: Option<ModelId>| {
                let (chat, new, effort) = (chat.clone(), model.clone(), effort.clone());
                let item = PopupMenuItem::new(label(&model)).checked(model == current);
                item.on_click(move |_, _, cx| {
                    let (new, effort) = (new.clone(), effort.clone());
                    let _ = chat.update(cx, |chat, cx| chat.set_model(new, effort, cx));
                })
            };
            let mut menu = menu.scrollable(true).item(item(None));
            if !recent.is_empty() {
                menu = menu.separator().label("Recent");
                for model in &recent {
                    menu = menu.item(item(Some(model.clone())));
                }
            }
            for (provider, models) in &groups {
                menu = menu.separator().label(provider.clone());
                for model in models {
                    menu = menu.item(item(Some(model.clone())));
                }
            }
            menu
        });
        menu.into_any_element()
    }

    /// The reasoning effort, for a model that has levels.
    fn effort_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (model, current, _) = self.settings();
        let efforts = self.info(&model)?.efforts.clone();
        if efforts.is_empty() {
            return None;
        }
        let label = |effort: &Option<Effort>| match effort {
            Some(effort) => format!("Effort {effort}"),
            None => "Default effort".to_string(),
        };
        let chat = cx.weak_entity();
        let button = Button::new("effort").label(label(&current)).ghost().small();
        let menu = button.dropdown_menu(move |mut menu, _, _| {
            let all = std::iter::once(None).chain(efforts.iter().cloned().map(Some));
            for effort in all {
                let (chat, model, new) = (chat.clone(), model.clone(), effort.clone());
                let item = PopupMenuItem::new(label(&effort)).checked(effort == current);
                menu = menu.item(item.on_click(move |_, _, cx| {
                    let (model, new) = (model.clone(), new.clone());
                    let _ = chat.update(cx, |chat, cx| chat.set_model(model, new, cx));
                }));
            }
            menu
        });
        Some(menu.into_any_element())
    }

    fn mode_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let (_, _, current) = self.settings();
        let chat = cx.weak_entity();
        let button = Button::new("mode")
            .label(mode_label(current))
            .ghost()
            .small();
        let menu = button.dropdown_menu(move |mut menu, _, _| {
            for mode in [Mode::Ask, Mode::AcceptEdits, Mode::Full, Mode::Plan] {
                let chat = chat.clone();
                let item = PopupMenuItem::new(mode_label(mode)).checked(mode == current);
                menu = menu.item(item.on_click(move |_, _, cx| {
                    let _ = chat.update(cx, |chat, cx| chat.set_mode(mode, cx));
                }));
            }
            menu
        });
        menu.into_any_element()
    }

    /// How full the context of the model is.
    fn context(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let used = self.transcript.context;
        if used == 0 {
            return None;
        }
        let (model, _, _) = self.settings();
        let window = self.info(&model).and_then(|info| info.context_window);
        let text = match window {
            Some(window) => format!("{} of {}", tokens(used), tokens(window)),
            None => tokens(used),
        };
        let line = div().id("context").role(Role::Status);
        let line = line.aria_label(format!("Context in the input {text}"));
        let color = cx.theme().muted_foreground;
        Some(
            line.text_xs()
                .text_color(color)
                .child(text)
                .into_any_element(),
        )
    }

    /// The inputs that wait for the turn, each with what the user can do with it.
    fn queue(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.transcript.queue.is_empty() {
            return None;
        }
        let theme = cx.theme();
        let (border, muted) = (theme.border, theme.muted_foreground);
        let rows = self
            .transcript
            .queue
            .iter()
            .enumerate()
            .map(|(at, waiting)| {
                let (kind, other, switch) = match waiting.how {
                    QueueKind::Queue => ("Queued", WhenBusy::Steer, "Steer"),
                    QueueKind::Steer => ("Steers", WhenBusy::Queue, "Queue"),
                };
                let text: String = readable(&waiting.text).chars().take(200).collect();
                let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                let text = match waiting.images.len() {
                    0 => text,
                    1 => format!("{text} (1 picture)").trim().to_string(),
                    n => format!("{text} ({n} pictures)").trim().to_string(),
                };
                let act = |after: fn(WhenBusy) -> Option<After>| {
                    let waiting = waiting.clone();
                    cx.listener(move |chat: &mut Self, _, _, _| {
                        chat.unqueue(&waiting, after(other))
                    })
                };
                let button = |id: &'static str, label: &str, what: String| {
                    let button = Button::new((id, at))
                        .label(label.to_string())
                        .ghost()
                        .xsmall();
                    button.accessibility_label(what)
                };
                let line = div().id(("waiting", at)).role(Role::Status);
                let line = line.aria_label(format!("{kind}: {text}"));
                h_flex()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .border_1()
                    .border_color(border)
                    .rounded_md()
                    .text_sm()
                    .child(div().flex_none().text_color(muted).child(kind))
                    .child(line.flex_1().min_w_0().truncate().child(text.clone()))
                    .child(
                        button("edit", "Edit", format!("Edit the waiting message {text}"))
                            .on_click(act(|_| Some(After::Edit))),
                    )
                    .child(
                        button(
                            "switch",
                            switch,
                            format!("{switch} the waiting message {text}"),
                        )
                        .on_click(act(|other| Some(After::Resend(other)))),
                    )
                    .child(
                        button(
                            "remove",
                            "Remove",
                            format!("Remove the waiting message {text}"),
                        )
                        .on_click(act(|_| None)),
                    )
            });
        Some(v_flex().gap_1().children(rows).into_any_element())
    }
}

fn mode_label(mode: Mode) -> &'static str {
    match mode {
        Mode::Ask => "Ask before changes",
        Mode::AcceptEdits => "Accept edits",
        Mode::Full => "Full access",
        Mode::Plan => "Plan",
    }
}

/// A file or what the clipboard has, as a picture for a model. The agent finds its
/// kind in its bytes.
fn encoded(bytes: &[u8]) -> Image {
    use base64::Engine as _;
    Image {
        media_type: String::new(),
        data: base64::engine::general_purpose::STANDARD.encode(bytes),
    }
}

/// The files that can be read. What is no picture is sorted out later, with a word
/// for the user.
fn pictures_in(paths: &[PathBuf]) -> Vec<Image> {
    let read = |path: &PathBuf| std::fs::read(path).ok();
    paths
        .iter()
        .filter_map(read)
        .map(|bytes| encoded(&bytes))
        .collect()
}

/// What a row shows after an answer about the files of its turn.
enum Shown {
    /// The files that a restore would change.
    Files(Vec<String>),
    /// The restore is done and can be taken back with this, or it was taken back.
    Restored(Option<contract_workspace::SnapshotId>),
}

/// What the user has typed after an `@` at the end of the text. The `@` begins a
/// word, so that an address of e-mail is none.
fn file_query(text: &str) -> Option<&str> {
    let at = text.rfind('@')?;
    let (before, query) = (&text[..at], &text[at + 1..]);
    let begins_word = before.chars().next_back().is_none_or(char::is_whitespace);
    (begins_word && !query.contains(char::is_whitespace)).then_some(query)
}

/// The drafts that the window kept for the server that it shows.
fn drafts(shell: &Arc<dyn UiShell>) -> HashMap<Option<SessionId>, String> {
    let kept = shell.state(DRAFTS);
    let kept: Drafts = kept
        .and_then(|kept| serde_json::from_value(kept).ok())
        .unwrap_or_default();
    let drafts = kept.0.into_iter().map(|(name, text)| {
        let session = Some(name).filter(|name| name != NEW).map(SessionId::new);
        (session, text)
    });
    drafts.collect()
}

/// Applies the events until the view shows another session.
async fn read(mut items: Items, chat: gpui::WeakEntity<Chat>, cx: &mut gpui::AsyncWindowContext) {
    let mut batch = Vec::new();
    while items.recv_many(&mut batch, BATCH).await > 0 {
        let applied = chat.update_in(cx, |chat, window, cx| {
            for item in batch.drain(..) {
                chat.apply(item, window, cx);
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
        let has_text = !self.input.read(cx).value().trim().is_empty();
        let send = cx.listener(|chat: &mut Self, _, window, cx| chat.submit(false, window, cx));
        // A running turn can always be stopped. A text can still be sent then: it waits,
        // or goes into the turn.
        let stop = is_running.then(|| {
            let stop = cx.listener(|chat: &mut Self, _, _, _| chat.stop());
            Button::new("stop")
                .label("Stop")
                .danger()
                .small()
                .on_click(stop)
        });
        let label = match (is_running, self.prefs.general.enter_while_busy) {
            (false, _) => "Send",
            (true, WhileBusy::Queue) => "Queue",
            (true, WhileBusy::Steer) => "Steer",
        };
        let send = (!is_running || has_text).then(|| {
            let button = Button::new("send").label(label).primary().small();
            button.disabled(self.is_sending).on_click(send)
        });
        let button = h_flex().gap_1().children(stop).children(send);
        let error = self.error.clone();
        let is_loading = self.session.is_some() && !self.transcript.is_complete;
        let is_new = self.session.is_none();
        let theme = cx.theme();
        let (border, danger, muted) = (theme.border, theme.danger, theme.muted_foreground);
        // Before the input sees the keys: it moves the cursor with them.
        // A picture in what the user pastes goes next to the text, not into it.
        let weak = cx.weak_entity();
        let on_paste = move |item: &ClipboardItem, _: &mut Window, cx: &mut gpui::App| {
            let taken = weak.update(cx, |chat, cx| chat.take_clipboard(item, cx));
            taken.unwrap_or(false)
        };
        let dropped = cx.listener(|chat: &mut Self, paths: &ExternalPaths, _, cx| {
            chat.add_pictures(pictures_in(paths.paths()), cx);
        });
        let up = cx.listener(|chat: &mut Self, _: &MoveUp, window, cx| {
            if chat.recall(-1, window, cx) {
                cx.stop_propagation();
            }
        });
        let down = cx.listener(|chat: &mut Self, _: &MoveDown, window, cx| {
            if chat.recall(1, window, cx) {
                cx.stop_propagation();
            }
        });
        let composer = v_flex()
            .on_drop(dropped)
            .p_3()
            .gap_2()
            .when(!is_new, |composer| {
                composer.border_t_1().border_color(border)
            })
            .children(self.queue(cx))
            .children(self.directory(cx))
            .children(self.session.is_none().then(|| self.tree.clone()))
            .children(self.files_found(cx))
            .children(self.picture_chips(cx))
            .child(
                // The input passes Enter on after it told about it, and then it
                // would also become a new line.
                div()
                    .capture_action(up)
                    .capture_action(down)
                    .on_action(|_: &Enter, _, _| {})
                    .child(
                        Textarea::new(&self.input)
                            .aria_label("Message")
                            .on_paste(on_paste),
                    ),
            )
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        h_flex()
                            .gap_1()
                            .child(self.model_menu(cx))
                            .children(self.effort_menu(cx))
                            .child(self.mode_menu(cx)),
                    )
                    .child(h_flex().gap_2().children(self.context(cx)).child(button)),
            );
        let notes = v_flex()
            .when(is_loading && error.is_none(), |all| {
                all.child(div().px_4().text_sm().text_color(muted).child("Loading"))
            })
            .when_some(error, |all, error| {
                let line = div()
                    .id("error")
                    .role(Role::Alert)
                    .aria_label(error.clone());
                all.child(line.px_4().text_sm().text_color(danger).child(error))
            });
        // A new session has nothing above the input, so the input is in the middle.
        if is_new {
            return v_flex().size_full().justify_center().items_center().child(
                v_flex()
                    .w_full()
                    .max_w(px(760.))
                    .child(notes)
                    .child(composer),
            );
        }
        v_flex()
            .size_full()
            .child(div().flex_1().min_h_0().child(list.size_full()))
            .child(notes)
            .child(composer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_typed_after_an_at_sign() {
        assert_eq!(file_query("look at @src/li"), Some("src/li"));
        assert_eq!(file_query("@"), Some(""));
        assert_eq!(file_query("first\n@a"), Some("a"));
        // The word is over, or it is an address.
        assert_eq!(file_query("look at @src/lib.rs now"), None);
        assert_eq!(file_query("write to me@example.org"), None);
        assert_eq!(file_query("no sign"), None);
    }
}
