mod effort;
mod images;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use contract_agent::{
    AgentError, AgentId, AgentInfo, AgentService, Answer, Effort, Image, MAX_INPUT_BYTES, Mode,
    ModelId, ModelInfo, QueueKind, RequestKey, Seq, SessionEvent, SessionId, SessionItem,
    UnqueueReason, WhenBusy,
};
use contract_remote::Connections;
use contract_ui::{
    Command, Contribution, ContributionId, DataContribution, Insert, Prefs, UiShell, WhileBusy,
};
use contract_workspace::{RestorePoint, Scope, WorkspaceService};
use gpui::{
    Anchor, AnyElement, AppContext as _, ClipboardEntry, ClipboardItem, Context, Div, Entity,
    ExternalPaths, Focusable as _, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, PathPromptOptions, Render, Role, SharedString,
    StatefulInteractiveElement as _, StyleRefinement, Styled as _, Subscription, Task, Window, div,
    px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{
    Enter, Escape, InputEvent, MoveDown, MoveUp, Position, Textarea, TextareaState,
};
use gpui_component::kbd::Kbd;
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_component::progress::ProgressCircle;
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use mh_core::Context as Plugin;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use ui_native_api::look::{self, IconName, colors, icon, icon_button, short_path, u};
use ui_native_api::{Followed, follow, on_runtime};

use crate::choice::{Choice, Choices};
use crate::directory::{Directory, Done};
use crate::machine::Machine;
use crate::row::{Changed, Row, RowEvent, is_asking};
use crate::send::{self, Prompt, Start, answer, respond};
use crate::transcript::{
    Change, Entry, LayoutItem, Returned, Transcript, Waiting, readable, tokens,
};
use crate::tree::Tree;

/// How many live events to take in one update.
const BATCH: usize = 64;

/// The key of the drafts in the state of the window.
const DRAFTS: &str = "chat.drafts";
/// The view of `ui-review`, by its name: this plugin does not know whether it is there.
const REVIEW: &str = "review";
/// How many files the list after an `@` has.
const MAX_FOUND: u32 = 8;
/// How many commands the list after a `/` shows.
const MAX_COMMANDS: usize = 8;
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

/// What the view needs from the other plugins.
pub struct Services {
    pub plugin: Plugin,
    pub agent: Arc<dyn AgentService>,
    pub files: Arc<dyn WorkspaceService>,
    pub shell: Arc<dyn UiShell>,
    /// The servers that the client knows. `None` when the agent is in this process.
    pub servers: Option<Arc<dyn Connections>>,
}

pub struct Chat {
    plugin: Plugin,
    agent: Arc<dyn AgentService>,
    files: Arc<dyn WorkspaceService>,
    shell: Arc<dyn UiShell>,
    /// `None` is a new session.
    session: Option<SessionId>,
    transcript: Transcript,
    /// Rows the scroller has asked for, plus any that needed focus or file counts.
    rows: HashMap<LayoutItem, Entity<Row>>,
    /// What the conversation shows: entries and the summaries of finished work.
    visible: Vec<LayoutItem>,
    /// Where each entry is in `visible`, when it is shown.
    entry_at: Vec<Option<usize>>,
    /// Where each work summary is in `visible`.
    work_at: Vec<Option<usize>>,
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
    agents: Vec<AgentInfo>,
    /// The agent has said which models and agents it has.
    is_listed: bool,
    machine: Machine,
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
    /// The commands of the window and of the agent, in the order of the list.
    commands: Vec<Contribution>,
    /// Which command of the list after a `/` is picked, counted from 0.
    command_at: usize,
    /// The message that the user wants to see, until its session is all there.
    wanted: Option<(SessionId, Seq)>,
    /// The home directory on the machine of the agent, for short paths.
    home: Option<PathBuf>,
    /// Reads the events of the session. It ends when it is replaced.
    _follow: Option<Task<()>>,
    /// The place that the drafts belong to.
    place: String,
    placed: watch::Receiver<String>,
    _tasks: [Task<()>; 7],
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
        services: Services,
        choices: Choices,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let Services {
            plugin,
            agent,
            files,
            shell,
            servers,
        } = services;
        let machine = Machine {
            plugin: plugin.clone(),
            shell: shell.clone(),
            servers,
        };
        let tree = {
            let (plugin, agent, files) = (plugin.clone(), agent.clone(), files.clone());
            cx.new(|_| Tree::new(plugin, agent, files))
        };
        let input = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx).submit_on_enter(true);
            input.set_auto_grow(2, 12, cx);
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
                // The list after a `/` starts over at its first command.
                chat.command_at = 0;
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
        let take_messages = cx.spawn_in(window, async move |chat, cx| {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                let wanted = match messages.recv().await {
                    Ok(wanted) => wanted,
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => return,
                };
                let taken = chat.update_in(cx, |chat: &mut Self, window, cx| {
                    chat.wanted = Some(wanted);
                    chat.go_to_wanted(window, cx);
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
        // The commands of the window and of the agent, for the list after a `/`.
        let mut listed = shell.commands();
        let follow_commands = cx.spawn(async move |chat, cx| {
            loop {
                let now = listed.borrow_and_update().clone();
                let set = chat.update(cx, |chat: &mut Self, cx| {
                    chat.commands = now;
                    cx.notify();
                });
                if set.is_err() || listed.changed().await.is_err() {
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
            rows: HashMap::new(),
            visible: Vec::new(),
            entry_at: Vec::new(),
            work_at: Vec::new(),
            scroller: cx.new(|cx| MessageScrollerState::new(0, cx)),
            input,
            drafts: kept,
            pictures: HashMap::new(),
            prompt: None,
            is_sending: false,
            error: None,
            models: Vec::new(),
            agents: Vec::new(),
            is_listed: false,
            machine,
            choice: choices.get(),
            choices,
            mine: HashSet::new(),
            after: HashMap::new(),
            recalled: None,
            directory,
            tree,
            found: Vec::new(),
            search: 0,
            commands: Vec::new(),
            command_at: 0,
            wanted: None,
            home: None,
            _follow: None,
            _tasks: [
                switch,
                follow_prefs,
                follow_choice,
                take_inserts,
                take_messages,
                follow_place,
                follow_commands,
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
        self.home = None;
        // Another server has other ones.
        (self.models, self.agents, self.is_listed) = (Vec::new(), Vec::new(), false);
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
        self.load_home(cx);
        let (lines, hint) = match session.is_some() {
            true => (1, "Reply…   @ files   / commands"),
            false => (
                4,
                "Describe the task or drop pictures here…   @ files   / commands",
            ),
        };
        self.input.update(cx, |input, cx| {
            input.set_auto_grow(lines, 12, cx);
            input.set_placeholder(hint, window, cx);
        });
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

    /// Lets the user choose pictures from the files of this machine.
    fn attach(&mut self, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Add".into()),
        });
        cx.spawn(async move |chat, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else {
                return;
            };
            let read = cx.background_spawn(async move { pictures_in(&paths) });
            let pictures = read.await;
            let _ = chat.update(cx, |chat: &mut Self, cx| chat.add_pictures(pictures, cx));
        })
        .detach();
    }

    /// The pictures that wait for the next message, and why the model would not take
    /// them, before the user sends them.
    fn picture_chips(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let pictures = self.waiting_pictures();
        if pictures.is_empty() {
            return None;
        }
        let c = colors(cx);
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
            let button = icon_button(
                ("no-picture", at),
                icon(IconName::X, 11.),
                format!("Remove picture {n}"),
            );
            let about = format!("{kind}, {size} KB");
            let chip = h_flex()
                .id(("picture", at))
                .role(Role::Note)
                .aria_label(format!("Picture {n}: {about}"))
                .h(u(26.))
                .pl(u(8.))
                .pr(u(3.))
                .gap(u(5.))
                .rounded(u(6.))
                .border_1()
                .border_color(c.edge)
                .text_size(u(12.))
                .child(icon(IconName::Image, 12.))
                .child(about)
                .child(button.size(u(20.)).on_click(remove));
            chips.push(chip);
        }
        let (model, _, _) = self.settings();
        let taken = self.info(&model).and_then(|info| info.images.as_deref());
        let is_taken =
            |picture: &Image| taken.is_some_and(|taken| taken.contains(&picture.media_type));
        // The models can still be loading. Then nothing is known, and nothing is said.
        let problem = (!self.models.is_empty() && !pictures.iter().all(is_taken)).then(|| {
            let text = if taken.is_none() {
                "Picture support is unknown for this model. Choose another model or remove the pictures."
            } else {
                "The model of this session does not take these pictures. Choose another model, or take them out."
            };
            let line = div().id("no-pictures").role(Role::Alert).aria_label(text);
            line.text_size(u(12.)).text_color(c.red).child(text)
        });
        let chips = h_flex().flex_wrap().gap(u(6.)).children(chips);
        let all = v_flex().gap(u(6.)).child(chips).children(problem);
        Some(all.into_any_element())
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
        let c = colors(cx);
        let mut rows = Vec::new();
        for (at, path) in self.found.iter().enumerate() {
            let name = path.display().to_string();
            let of = path.clone();
            let pick = cx.listener(move |chat: &mut Self, _, window, cx| {
                chat.pick(&of, window, cx);
            });
            let content = h_flex()
                .w_full()
                .min_w_0()
                .gap(u(8.))
                .child(icon(IconName::File, 13.).text_color(c.muted))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(u(12.))
                        .child(name.clone()),
                );
            let row = look::row(("found", at), format!("File {name}"), false, content);
            rows.push(row.h(u(28.)).on_click(pick));
        }
        let list = v_flex()
            .id("files-found")
            .role(Role::Group)
            .aria_label("Files that fit")
            .w_full()
            .p(u(4.))
            .rounded(u(8.))
            .border_1()
            .border_color(c.edge)
            .bg(cx.theme().popover)
            .children(rows);
        Some(list.into_any_element())
    }

    /// The commands that fit to what the user has typed after a `/` at the start of the
    /// text. Empty when there is no such `/`.
    fn fitting_commands(&self, cx: &Context<Self>) -> Vec<&Contribution> {
        let text = self.input.read(cx).value().to_string();
        let Some(query) = command_query(&text) else {
            return Vec::new();
        };
        self.commands
            .iter()
            .filter(|contribution| match &contribution.item {
                DataContribution::Command(command) => fits(command, query),
                DataContribution::StatusItem(_) | DataContribution::Panel(_) => false,
            })
            .collect()
    }

    /// The command that the user picked in the list after a `/`.
    fn picked_command(&self, cx: &Context<Self>) -> Option<ContributionId> {
        let fitting = self.fitting_commands(cx);
        let at = self.command_at.min(fitting.len().checked_sub(1)?);
        fitting.get(at).map(|contribution| contribution.id.clone())
    }

    /// Moves the picked command of the list after a `/`. Returns whether the list was
    /// there.
    fn pick_command(&mut self, step: isize, cx: &mut Context<Self>) -> bool {
        let count = self.fitting_commands(cx).len() as isize;
        if count == 0 {
            return false;
        }
        let now = (self.command_at as isize).min(count - 1);
        self.command_at = now.saturating_add(step).rem_euclid(count) as usize;
        cx.notify();
        true
    }

    /// Runs a command, and takes the `/` and what the user typed after it away.
    fn run_command(&mut self, id: ContributionId, window: &mut Window, cx: &mut Context<Self>) {
        self.command_at = 0;
        self.input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        self.keep_draft(cx);
        self.shell.run_command(&id);
        cx.notify();
    }

    /// Takes the list after a `/` away, with the text that made it. Returns whether the
    /// list was there.
    fn leave_commands(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.fitting_commands(cx).is_empty() {
            return false;
        }
        self.command_at = 0;
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.keep_draft(cx);
        cx.notify();
        true
    }

    /// The commands to choose from, above the input.
    fn commands_found(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let fitting = self.fitting_commands(cx);
        if fitting.is_empty() {
            return None;
        }
        let c = colors(cx);
        let picked = self.command_at.min(fitting.len() - 1);
        let mut rows = Vec::new();
        for (at, contribution) in fitting.iter().take(MAX_COMMANDS).enumerate() {
            let DataContribution::Command(command) = &contribution.item else {
                continue;
            };
            let title = command.title.clone();
            let keys = command.shortcut.as_deref().and_then(look::keys);
            let id = contribution.id.clone();
            let pick = cx.listener(move |chat: &mut Self, _, window, cx| {
                chat.run_command(id.clone(), window, cx);
            });
            let content = h_flex()
                .w_full()
                .min_w_0()
                .gap(u(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(u(13.))
                        .child(title.clone()),
                )
                .children(keys.map(Kbd::new));
            let label = format!("Command {title}");
            let row = look::row(("command", at), label, at == picked, content);
            rows.push(row.h(u(28.)).on_click(pick));
        }
        let more = fitting.len().saturating_sub(MAX_COMMANDS);
        let rest = (more > 0).then(|| {
            div()
                .px(u(8.))
                .py(u(4.))
                .text_size(u(12.))
                .text_color(c.muted)
                .child(format!("and {more} more"))
        });
        let list = v_flex()
            .id("commands-found")
            .role(Role::Group)
            .aria_label("Commands that fit")
            .w_full()
            .p(u(4.))
            .rounded(u(8.))
            .border_1()
            .border_color(c.edge)
            .bg(cx.theme().popover)
            .children(rows)
            .children(rest);
        Some(list.into_any_element())
    }

    /// Asks what a turn changed, for the row at its end.
    fn count_changes(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        let mut entries = self.transcript.entries().iter().enumerate();
        let Some((at, Entry::Footer(footer))) =
            entries.rfind(|(_, e)| matches!(e, Entry::Footer(_)))
        else {
            return;
        };
        let turn = footer.turn.clone();
        let row = self.row(LayoutItem::Entry(at), window, cx);
        let files = self.files.clone();
        let changes = on_runtime(&self.plugin, async move {
            files.changes(session, Scope::Turn(turn)).await
        });
        cx.spawn(async move |_, cx| {
            // Without an answer the row says nothing about files.
            if let Ok(Ok(changes)) = changes.await {
                let changed = Changed {
                    files: changes.len(),
                    added: changes.iter().map(|change| change.added as usize).sum(),
                    removed: changes.iter().map(|change| change.removed as usize).sum(),
                };
                row.update(cx, |row, cx| row.set_changed(changed, cx));
            }
        })
        .detach();
    }

    /// Brings the message that the user asked for into view, as soon as the whole
    /// conversation is there: before that, new rows would move it away again.
    fn go_to_wanted(&mut self, window: &Window, cx: &mut Context<Self>) {
        let is_here = |(session, _): &(SessionId, Seq)| self.session.as_ref() == Some(session);
        if !self.transcript.is_complete || !self.wanted.as_ref().is_some_and(is_here) {
            return;
        }
        let Some((_, seq)) = self.wanted.take() else {
            return;
        };
        if let Some(at) = self.transcript.message(seq) {
            // A message in the work of a finished turn is folded: open it first.
            if self.entry_at.get(at).copied().flatten().is_none()
                && let Some(group) = self.transcript.work_of(at)
            {
                let row = self.row(LayoutItem::Work(group), window, cx);
                row.update(cx, |row, cx| row.set_open(true, cx));
                self.relayout(cx);
            }
            if let Some(pos) = self.entry_at.get(at).copied().flatten() {
                self.scroller
                    .update(cx, |state, cx| state.scroll_to_item(pos, cx));
                cx.notify();
            }
        }
    }

    /// In particular, do not create Markdown parsers, timers or diffs for the
    /// folded work of every past turn when opening a conversation.
    fn row(&mut self, item: LayoutItem, window: &Window, cx: &mut Context<Self>) -> Entity<Row> {
        if let Some(row) = self.rows.get(&item) {
            return row.clone();
        }
        let (entry, place) = match item {
            LayoutItem::Entry(at) => (self.transcript.entries()[at].clone(), self.cwd()),
            LayoutItem::Work(group) => (Entry::Work(self.transcript.summary(group)), None),
        };
        let row = cx.new(|cx| Row::new(entry, place, cx));
        cx.subscribe_in(&row, window, Self::on_row).detach();
        self.rows.insert(item, row.clone());
        row
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        // Releasing a long session's tool outputs and pictures is work too.
        let previous = std::mem::take(&mut self.transcript);
        if !previous.entries().is_empty() {
            cx.background_spawn(async move { drop(previous) }).detach();
        }
        self.rows.clear();
        self.visible.clear();
        self.entry_at.clear();
        self.work_at.clear();
        self.scroller.update(cx, |state, cx| state.reset(0, cx));
    }

    fn loaded(&mut self, history: Transcript, window: &mut Window, cx: &mut Context<Self>) {
        self.transcript = history;
        self.relayout(cx);
        // A request that was waiting when the user came takes the keys too.
        if let Some(at) = self
            .transcript
            .entries()
            .iter()
            .rposition(|e| is_asking(e).is_some())
        {
            self.focus_request(at, window, cx);
        }
        self.count_changes(window, cx);
        self.returned(window, cx);
        self.go_to_wanted(window, cx);
        cx.notify();
    }

    fn returned(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for back in std::mem::take(&mut self.transcript.returned) {
            self.came_back(back, window, cx);
        }
    }

    fn apply(
        &mut self,
        item: Followed<SessionItem, AgentError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match item {
            Followed::Start | Followed::Item(SessionItem::Reset) => {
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
                let ended = matches!(
                    item,
                    SessionItem::Durable {
                        event: SessionEvent::TurnEnded { .. },
                        ..
                    }
                );
                for change in self.transcript.apply(item) {
                    self.change(change, window, cx);
                }
                if ended {
                    self.count_changes(window, cx);
                }
                self.returned(window, cx);
            }
        }
        cx.notify();
    }

    /// Rebuilds what the conversation shows from the transcript and the open work
    /// summaries, and tells the scroller how the list changed.
    fn relayout(&mut self, cx: &mut Context<Self>) {
        let items = self.transcript.layout(|group| {
            self.rows
                .get(&LayoutItem::Work(group))
                .is_some_and(|row| row.read(cx).is_open())
        });
        let old = std::mem::replace(&mut self.visible, items);
        self.entry_at = vec![None; self.transcript.entries().len()];
        self.work_at = vec![None; self.transcript.works().len()];
        for (pos, item) in self.visible.iter().enumerate() {
            match item {
                LayoutItem::Entry(at) => {
                    if let Some(slot) = self.entry_at.get_mut(*at) {
                        *slot = Some(pos);
                    }
                }
                LayoutItem::Work(group) => {
                    if let Some(slot) = self.work_at.get_mut(*group) {
                        *slot = Some(pos);
                    }
                }
            }
        }
        let old_len = old.len();
        let new_len = self.visible.len();
        let mut prefix = 0;
        while prefix < old_len && prefix < new_len && old[prefix] == self.visible[prefix] {
            prefix += 1;
        }
        let mut suffix = 0;
        while suffix < old_len - prefix
            && suffix < new_len - prefix
            && old[old_len - 1 - suffix] == self.visible[new_len - 1 - suffix]
        {
            suffix += 1;
        }
        let old_range = prefix..old_len - suffix;
        let new_end = new_len - suffix;
        let count = new_end - prefix;
        if old_range.is_empty() && count == 0 {
            return;
        }
        self.scroller.update(cx, |state, cx| {
            if old_range.start == old_range.end && old_range.start == state.item_count() {
                state.append(count, cx);
            } else if state.splice(old_range, count, cx) {
                if new_end > prefix {
                    state.remeasure_items(prefix..new_end, cx);
                }
            } else {
                state.reset(new_len, cx);
            }
        });
        cx.notify();
    }

    fn change(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        let at = match change {
            Change::Cleared => return self.clear(cx),
            Change::New => {
                let at = self.entry_at.len();
                self.entry_at.push(Some(self.visible.len()));
                self.visible.push(LayoutItem::Entry(at));
                self.scroller.update(cx, |state, cx| state.append(1, cx));
                at
            }
            Change::Changed(at) => {
                if let Some(row) = self.rows.get(&LayoutItem::Entry(at)) {
                    let entry = self.transcript.entries()[at].clone();
                    row.update(cx, |row, cx| row.set(entry, cx));
                }
                if let Some(pos) = self.entry_at.get(at).copied().flatten() {
                    self.scroller
                        .update(cx, |state, cx| state.remeasure_items(pos..pos + 1, cx));
                }
                at
            }
            Change::Work(group) => {
                if let Some(row) = self.rows.get(&LayoutItem::Work(group)) {
                    let summary = self.transcript.summary(group);
                    row.update(cx, |row, cx| row.set(Entry::Work(summary), cx));
                }
                let following = self.scroller.read(cx).is_following_tail();
                self.relayout(cx);
                if following {
                    self.scroller
                        .update(cx, |state, cx| state.scroll_to_end(cx));
                }
                return;
            }
        };
        if is_asking(&self.transcript.entries()[at]).is_some() {
            self.focus_request(at, window, cx);
        }
    }

    fn focus_request(&mut self, at: usize, window: &Window, cx: &mut Context<Self>) {
        // Not while the user types: a key for the text must not become an answer.
        if self.input.read(cx).value().is_empty() {
            let row = self.row(LayoutItem::Entry(at), window, cx);
            if row.read(cx).asks() {
                row.update(cx, |row, cx| row.take_keys(cx));
            }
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
            RowEvent::Image(uri) => self.load_image(row, uri.clone(), cx),
            RowEvent::Job(id) => self.shell.show_job(id.clone()),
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
                let item = self.rows.iter().find(|(_, other)| *other == row);
                let pos = item.and_then(|(item, _)| match *item {
                    LayoutItem::Entry(at) => self.entry_at[at],
                    LayoutItem::Work(group) => self.work_at[group],
                });
                if let Some(pos) = pos {
                    self.scroller
                        .update(cx, |state, cx| state.remeasure_items(pos..pos + 1, cx));
                }
            }
            RowEvent::WorkToggled => self.relayout(cx),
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
            Insert::Directory(path) => {
                self.directory
                    .update(cx, |directory, cx| directory.go(&path, window, cx));
                return self.look_for_branches(cx);
            }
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
        // The command of the list after a `/` runs instead of sending the message.
        if let Some(id) = self.picked_command(cx) {
            self.run_command(id, window, cx);
            return;
        }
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
        let start = if self.session.is_some() {
            Start::default()
        } else {
            let (model, effort, mode) = self.settings();
            Start {
                agent: Some(self.agent_of_now()),
                model,
                effort,
                mode,
                cwd: self.directory.read(cx).value(cx),
                worktree: self.tree.read(cx).value(),
            }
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
        let asked = on_runtime(&self.plugin, async move {
            (agent.list_models().await, agent.list_agents().await)
        });
        self._models = cx.spawn(async move |chat, cx| {
            let Ok((models, agents)) = asked.await else {
                return;
            };
            let _ = chat.update(cx, |chat, cx| {
                // Without an answer, what is known stays.
                chat.models = models.unwrap_or(std::mem::take(&mut chat.models));
                chat.agents = agents.unwrap_or(std::mem::take(&mut chat.agents));
                chat.is_listed = true;
                cx.notify();
            });
        });
    }

    /// Asks where the home directory is on the machine of the agent.
    fn load_home(&mut self, cx: &mut Context<Self>) {
        if self.home.is_some() {
            return;
        }
        let agent = self.agent.clone();
        let listing = on_runtime(&self.plugin, async move {
            agent.list_directories(Some(PathBuf::from("~"))).await
        });
        let place = self.place.clone();
        cx.spawn(async move |chat, cx| {
            // Without an answer the paths are only longer.
            let Ok(Ok(listing)) = listing.await else {
                return;
            };
            let _ = chat.update(cx, |chat: &mut Self, cx| {
                if chat.place != place {
                    return;
                }
                chat.home = Some(listing.path.clone());
                chat.directory.update(cx, |directory, cx| {
                    directory.set_home(listing.path, cx);
                });
                let place = chat.cwd();
                for row in chat.rows.values() {
                    row.update(cx, |row, cx| row.set_place(place.clone(), cx));
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Where the agent works in the session on the screen, as a short path.
    fn cwd(&self) -> Option<SharedString> {
        let cwd = self.transcript.cwd.as_ref()?;
        let short = short_path(cwd, self.home.as_deref());
        Some(readable(&short).into())
    }

    /// Below the input: where the agent works, and what the keys do.
    fn below(&self, cx: &Context<Self>) -> AnyElement {
        let c = colors(cx);
        let cwd = self.transcript.cwd.as_ref();
        let whole = cwd.map(|cwd| readable(&cwd.to_string_lossy()));
        let place = self.cwd().map(|short| {
            let line = h_flex()
                .id("directory")
                .role(Role::Label)
                .aria_label(format!("Directory {}", whole.unwrap_or_default()))
                .min_w_0()
                .gap(u(5.));
            line.child(icon(IconName::Folder, 12.)).child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis_start()
                    .child(short),
            )
        });
        let is_running = self.transcript.turn.is_some();
        let hint = match (is_running, self.prefs.general.enter_while_busy) {
            (false, _) => "Enter sends",
            (true, WhileBusy::Queue) => "Enter queues",
            (true, WhileBusy::Steer) => "Enter steers",
        };
        h_flex()
            .w_full()
            .px(u(4.))
            .gap(u(12.))
            .text_size(u(12.))
            .text_color(c.muted)
            .child(h_flex().flex_1().min_w_0().children(place))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(format!("{hint}  ·  Shift+Enter for a new line")),
            )
            .into_any_element()
    }

    /// The explicit choices, before resolving the defaults.
    fn selected(&self) -> (Option<ModelId>, Option<Effort>, Mode) {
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

    /// What the session uses, or what will be sent when the next one is created.
    fn settings(&self) -> (Option<ModelId>, Option<Effort>, Mode) {
        let (model, effort, mode) = self.selected();
        let model = self.model_or_default(model);
        let effort = if self.session.is_none() {
            match self.info(&model) {
                Some(info) => info.preferred_effort(effort.as_ref()).cloned(),
                // An explicit choice still works before the catalog comes in.
                None if !self.is_listed => effort,
                None => None,
            }
        } else {
            effort
        };
        (model, effort, mode)
    }

    fn model_or_default(&self, model: Option<ModelId>) -> Option<ModelId> {
        model.or_else(|| {
            let agent = self.agent_of_now();
            self.agents
                .iter()
                .find(|info| info.id == agent)?
                .model
                .clone()
        })
    }

    /// A menu keeps the items that it opens with. So one with the models or the agents
    /// waits until the agent has said what they are.
    fn when_listed(&self, button: Button, cx: &gpui::App) -> Button {
        match self.is_listed {
            true => button,
            false => button.disabled(true).text_color(colors(cx).faint),
        }
    }

    /// The agent of the session on the screen, or of the next new one. One that is gone
    /// since the last time cannot start a session.
    fn agent_of_now(&self) -> AgentId {
        let all = &self.agents;
        let is_there = |id: &AgentId| all.is_empty() || all.iter().any(|agent| agent.id == *id);
        let chosen = match self.session {
            Some(_) => self.transcript.agent.clone(),
            None => self.choice.agent.clone().filter(is_there),
        };
        chosen.unwrap_or_else(|| AgentId::new(send::DEFAULT))
    }

    /// Which agent works. Only a new session can have another one.
    fn agent_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let now = self.agent_of_now();
        let label = format!("Agent {now}");
        let shown = div().child(now.to_string());
        if self.session.is_some() {
            let shown = shown.id("agent").role(Role::Label).aria_label(label);
            return shown.px(u(7.)).into_any_element();
        }
        let (chat, agents) = (cx.weak_entity(), self.agents.clone());
        let button = self.when_listed(chooser("agent", label, shown, cx), cx);
        let menu = button.dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
            for agent in &agents {
                let (chat, id) = (chat.clone(), agent.id.clone());
                let (name, about) = (agent.id.to_string(), agent.description.clone());
                let label = format!("Agent {name}: {about}");
                let item = PopupMenuItem::element(move |_, cx| {
                    let about = div()
                        .text_size(u(12.))
                        .text_color(colors(cx).muted)
                        .child(about.clone());
                    v_flex().py(u(2.)).child(name.clone()).child(about)
                });
                let item = item.accessibility_label(label).checked(agent.id == now);
                menu = menu.item(item.on_click(move |_, _, cx| {
                    let id = id.clone();
                    let _ = chat.update(cx, |chat, _| {
                        chat.choices.change(|choice| choice.agent = Some(id));
                    });
                }));
            }
            menu
        });
        menu.into_any_element()
    }

    /// What the list of the models says about a model.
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
        let used = self.model_or_default(model.clone());
        let info = self.info(&used);
        let effort = effort.filter(|level| info.is_some_and(|info| info.efforts.contains(level)));
        let applied = info
            .and_then(|info| info.preferred_effort(effort.as_ref()))
            .cloned();
        self.choices.change(|choice| {
            choice.use_model(model.clone());
            choice.effort = effort.clone();
        });
        if let Some(session) = self.session.clone() {
            let (agent, shell) = (self.agent.clone(), self.shell.clone());
            drop(on_runtime(&self.plugin, async move {
                if let Err(error) = agent.set_model(session, model, applied).await {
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
        let (current, _, _) = self.settings();
        let (_, effort, _) = self.selected();
        let label = |model: &Option<ModelId>| match model {
            Some(model) => model.to_string(),
            None => "Choose model".to_string(),
        };
        let hidden = &self.prefs.models.hidden;
        let is_shown = |model: &ModelId| {
            !hidden.contains(&model.to_string()) || Some(model) == current.as_ref()
        };
        let models = self
            .models
            .iter()
            .map(|info| &info.id)
            .filter(|id| is_shown(id))
            .cloned()
            .collect();
        let chat = cx.weak_entity();
        // The name of the provider is in the menu.
        let short = current.as_ref().map(|model| model.model.clone());
        let shown = div().max_w(u(220.)).truncate();
        let shown = shown.child(short.unwrap_or_else(|| label(&None)));
        let button = chooser("model", label(&current), shown, cx);
        let button = self.when_listed(button, cx);
        look::ModelMenu {
            models,
            recent: self.choice.recent.clone(),
            current,
        }
        .popover(button, Anchor::BottomLeft, move |model, cx| {
            let _ = chat.update(cx, |chat, cx| {
                chat.set_model(Some(model), effort.clone(), cx)
            });
        })
    }

    fn mode_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let (_, _, current) = self.selected();
        let chat = cx.weak_entity();
        let shown = h_flex()
            .gap(u(5.))
            .child(icon(IconName::Shield, 13.))
            .child(match current {
                Mode::Ask => "Ask first",
                other => mode_label(other),
            });
        let button = chooser("mode", mode_label(current).to_string(), shown, cx);
        let menu = button.dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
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

    /// How full the context of the model is: a ring, when the size is known.
    fn context(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let used = self.transcript.context;
        if used == 0 {
            return None;
        }
        let c = colors(cx);
        // The last reply also identifies the model if nothing else does.
        let model = self.settings().0.or(self.transcript.answered_by.clone());
        let window = self.info(&model).and_then(|info| info.context_window);
        let text = match window {
            Some(window) => format!("{} of {}", tokens(used), tokens(window)),
            None => tokens(used),
        };
        let part = window.filter(|window| *window > 0);
        let part = part.map(|window| (used as f32 / window as f32 * 100.0).min(100.0));
        let ring = part.map(|part| {
            let ring = ProgressCircle::new("ring").value(part).color(c.accent);
            ring.with_size(u(16.).to_pixels(cx.theme().font_size))
        });
        let shown = part.map_or(tokens(used), |part| format!("{part:.0}%"));
        let line = h_flex()
            .id("context")
            .role(Role::Status)
            .aria_label(format!("Context in the input {text}"))
            .flex_none()
            .gap(u(6.))
            .mr(u(6.))
            .text_color(c.muted)
            .children(ring)
            .child(shown);
        Some(line.into_any_element())
    }

    /// The inputs that wait for the turn, each with what the user can do with it.
    fn queue(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let c = colors(cx);
        let waiting = self.transcript.queue.iter().enumerate();
        let rows = waiting.map(|(at, waiting)| {
            let (kind, other, switch, act_name) = match waiting.how {
                QueueKind::Queue => ("Queued", WhenBusy::Steer, "Steer", "Send now"),
                QueueKind::Steer => ("Steers", WhenBusy::Queue, "Queue", "Send later"),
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
                cx.listener(move |chat: &mut Self, _, _, _| chat.unqueue(&waiting, after(other)))
            };
            let small = |id: &'static str, name: IconName, what: String| {
                icon_button((id, at), icon(name, 12.), what).size(u(20.))
            };
            let line = div()
                .id(("waiting", at))
                .role(Role::Status)
                .aria_label(format!("{kind}: {text}"));
            let switch = Button::new(("switch", at))
                .ghost()
                .h(u(20.))
                .px(u(4.))
                .accessibility_label(format!("{switch} the waiting message {text}"))
                .child(
                    div()
                        .text_size(u(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(act_name),
                );
            let edit = small(
                "edit",
                IconName::Pencil,
                format!("Edit the waiting message {text}"),
            );
            let remove = small(
                "remove",
                IconName::X,
                format!("Remove the waiting message {text}"),
            );
            h_flex()
                .w_full()
                .px(u(10.))
                .py(u(6.))
                .gap(u(8.))
                .bg(c.bubble)
                .rounded(u(8.))
                .text_size(u(12.))
                .child(div().flex_none().text_color(c.accent).child(kind))
                .child(line.flex_1().min_w_0().truncate().child(text.clone()))
                .child(switch.on_click(act(|other| Some(After::Resend(other)))))
                .child(edit.on_click(act(|_| Some(After::Edit))))
                .child(remove.on_click(act(|_| None)))
                .into_any_element()
        });
        rows.collect()
    }

    /// The buttons that stop the turn and that send the message.
    fn send_buttons(&self, cx: &mut Context<Self>) -> Div {
        let c = colors(cx);
        let is_running = self.transcript.turn.is_some();
        // A running turn can always be stopped. A text can still be sent then: it waits,
        // or goes into the turn.
        let stop = is_running.then(|| {
            let stop = cx.listener(|chat: &mut Self, _, _, _| chat.stop());
            Button::new("stop")
                .size(u(28.))
                .p_0()
                .rounded(px(999.))
                .bg(c.ground)
                .border_color(c.edge)
                .tooltip("Stop")
                .child(div().size(u(9.)).rounded(u(1.5)).bg(c.text))
                .on_click(stop)
        });
        let label = match (is_running, self.prefs.general.enter_while_busy) {
            (false, _) => "Send",
            (true, WhileBusy::Queue) => "Queue",
            (true, WhileBusy::Steer) => "Steer",
        };
        let send = cx.listener(|chat: &mut Self, _, window, cx| chat.submit(false, window, cx));
        let send = Button::new("send")
            .primary()
            .size(u(28.))
            .p_0()
            .rounded(px(999.))
            .tooltip(label)
            .disabled(self.is_sending)
            .child(icon(IconName::ArrowUp, 14.))
            .on_click(send);
        h_flex().flex_none().gap(u(4.)).children(stop).child(send)
    }

    /// The box with the text, the pictures and the settings of the next message.
    fn composer(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let c = colors(cx);
        // A picture in what the user pastes goes next to the text, not into it.
        let weak = cx.weak_entity();
        let on_paste = move |item: &ClipboardItem, _: &mut Window, cx: &mut gpui::App| {
            let taken = weak.update(cx, |chat, cx| chat.take_clipboard(item, cx));
            taken.unwrap_or(false)
        };
        // Before the input sees the keys: it moves the cursor with them.
        let up = cx.listener(|chat: &mut Self, _: &MoveUp, window, cx| {
            if chat.pick_command(-1, cx) || chat.recall(-1, window, cx) {
                cx.stop_propagation();
            }
        });
        let down = cx.listener(|chat: &mut Self, _: &MoveDown, window, cx| {
            if chat.pick_command(1, cx) || chat.recall(1, window, cx) {
                cx.stop_propagation();
            }
        });
        // Escape takes the list after a `/` away, with what the user typed.
        let escape = cx.listener(|chat: &mut Self, _: &Escape, window, cx| {
            if chat.leave_commands(window, cx) {
                cx.stop_propagation();
            }
        });
        let text = Textarea::new(&self.input)
            .appearance(false)
            .text_size(u(15.))
            .aria_label("Message")
            .on_paste(on_paste);
        // The input passes Enter on after it told about it, and then it would also
        // become a new line.
        let text = div()
            .w_full()
            .mx(u(-8.))
            .capture_action(up)
            .capture_action(down)
            .capture_action(escape)
            .on_action(|_: &Enter, _, _| {})
            .child(text);
        let add = cx.listener(|chat: &mut Self, _, _, cx| chat.attach(cx));
        let add = icon_button("attach", icon(IconName::Plus, 15.), "Add pictures").on_click(add);
        let settings = h_flex()
            .w_full()
            .flex_wrap()
            .gap(u(2.))
            .text_size(u(12.))
            .text_color(c.soft)
            .child(add.ml(u(-6.)))
            .child(self.agent_menu(cx))
            .child(self.model_menu(cx))
            .children(self.effort_shifter(cx))
            .child(self.mode_menu(cx))
            // In a narrow window these go to a line of their own, together.
            .child(
                h_flex()
                    .flex_none()
                    .ml_auto()
                    .gap(u(2.))
                    .children(self.context(cx))
                    .child(self.send_buttons(cx)),
            );
        let has_keys = self.input.focus_handle(cx).is_focused(window);
        v_flex()
            .w_full()
            .pl(u(16.))
            .pr(u(10.))
            .pt(u(10.))
            .pb(u(8.))
            .gap(u(6.))
            .rounded(u(12.))
            .border_1()
            .border_color(if has_keys { c.accent } else { c.heavy_edge })
            .bg(c.ground)
            .children(self.picture_chips(cx))
            .child(text)
            .child(settings)
    }

    /// What went wrong, and that the conversation is still on its way.
    fn notes(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let c = colors(cx);
        if let Some(error) = self.error.clone() {
            let line = h_flex()
                .id("error")
                .role(Role::Alert)
                .aria_label(error.clone())
                .w_full()
                .gap(u(8.))
                .px(u(12.))
                .py(u(8.))
                .rounded(u(8.))
                .border_1()
                .border_color(c.red_edge)
                .bg(c.red_ground)
                .text_color(c.red)
                .child(icon(IconName::CircleAlert, 14.))
                .child(div().flex_1().min_w_0().child(error));
            return Some(line.into_any_element());
        }
        let is_loading = self.session.is_some() && !self.transcript.is_complete;
        let text = div().px(u(4.)).text_color(c.muted).child("Loading");
        is_loading.then(|| text.into_any_element())
    }

    /// The screen of a new session: the text in the middle, and below it where the
    /// session works.
    fn start_screen(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let question = "What should the agent work on?";
        let title = look::headline(32., cx)
            .id("question")
            .role(Role::Heading)
            .aria_label(question)
            .mb(u(6.))
            .child(question);
        let chips = h_flex()
            .flex_wrap()
            .gap(u(6.))
            .child(self.machine.chip(cx))
            .child(Directory::chip(&self.directory, cx))
            .child(self.tree.clone());
        let column = v_flex()
            .w_full()
            .max_w(u(776.))
            .px(u(28.))
            .py(u(20.))
            .gap(u(14.))
            .child(title)
            .children(self.notes(cx))
            .children(self.commands_found(cx))
            .child(self.composer(window, cx))
            .child(chips)
            .child(self.directory.clone());
        // In the middle while there is room, and it scrolls when there is not.
        div()
            .id("start")
            .size_full()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .w_full()
                    .min_h_full()
                    .items_center()
                    .justify_center()
                    .child(column),
            )
            .into_any_element()
    }
}

/// A button of the settings below the text. A click lists the choices.
fn chooser(id: &'static str, label: String, shown: Div, cx: &gpui::App) -> Button {
    let arrow = icon(IconName::ChevronDown, 12.).text_color(colors(cx).muted);
    let shown = h_flex().gap(u(5.)).child(shown).child(arrow);
    Button::new(id)
        .ghost()
        .h(u(28.))
        .px(u(7.))
        .text_color(colors(cx).soft)
        .accessibility_label(label)
        .child(shown.text_size(u(12.)))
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

/// What the user has typed after a `/` at the start of the text. The `/` begins a
/// command only while the text is one line.
fn command_query(text: &str) -> Option<&str> {
    let rest = text.strip_prefix('/')?;
    (!rest.contains('\n')).then_some(rest)
}

/// Whether a command fits to what the user typed after a `/`: every word has to be in
/// the title or in the name, in any order and any case.
fn fits(command: &Command, query: &str) -> bool {
    let title = command.title.to_lowercase();
    let name = command.name.as_deref().unwrap_or_default().to_lowercase();
    let query = query.to_lowercase();
    query
        .split_whitespace()
        .all(|word| title.contains(word) || name.contains(word))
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

/// Reconstruct the transcript off the UI thread, without drawing intermediate
/// versions of old turns. Give the same receiver back at the first snapshot so
/// that live events already in the channel are neither lost nor replayed.
async fn replay(mut items: Items) -> Option<(Items, Result<Transcript, AgentError>)> {
    let mut history = Transcript::default();
    loop {
        match items.recv().await? {
            Followed::Start => history = Transcript::default(),
            Followed::Failed(error) => return Some((items, Err(error))),
            Followed::Item(item) => {
                history.apply(item);
                if history.is_complete {
                    return Some((items, Ok(history)));
                }
            }
        }
    }
}

/// Applies the events until the view shows another session. Dropping this task
/// also cancels a replay in progress and drops the old subscription.
async fn read(mut items: Items, chat: gpui::WeakEntity<Chat>, cx: &mut gpui::AsyncWindowContext) {
    while let Some(first) = items.recv().await {
        let applied = chat.update_in(cx, |chat, window, cx| {
            let more = std::iter::from_fn(|| items.try_recv().ok());
            for item in std::iter::once(first).chain(more).take(BATCH) {
                let restart = matches!(item, Followed::Start | Followed::Item(SessionItem::Reset));
                chat.apply(item, window, cx);
                if restart {
                    return true;
                }
            }
            false
        });
        let Ok(restart) = applied else {
            return;
        };
        if restart {
            let Some((rest, result)) = cx.background_spawn(replay(items)).await else {
                return;
            };
            items = rest;
            let loaded = chat.update_in(cx, |chat, window, cx| match result {
                Ok(history) => chat.loaded(history, window, cx),
                Err(error) => chat.apply(Followed::Failed(error), window, cx),
            });
            if loaded.is_err() {
                return;
            }
        }
        // A ready receiver can otherwise keep this task on the UI thread
        // across arbitrarily many batches without letting a click through.
        if !items.is_empty() {
            tokio::task::yield_now().await;
        }
    }
}

impl Render for Chat {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dropped = cx.listener(|chat: &mut Self, paths: &ExternalPaths, _, cx| {
            chat.add_pictures(pictures_in(paths.paths()), cx);
        });
        let over = cx.theme().drop_target;
        // Pictures can be dropped anywhere.
        let view = v_flex()
            .size_full()
            .text_size(u(13.))
            .on_drop(dropped)
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(over));
        // A new session has nothing above the input, so the input is in the middle.
        if self.session.is_none() {
            return view.child(self.start_screen(window, cx));
        }
        let rows = RefCell::new(cx.processor(|chat: &mut Self, at: usize, window, cx| {
            let item = chat.visible.get(at).copied();
            let row = item.map(|item| chat.row(item, window, cx));
            div().children(row).into_any_element()
        }));
        let list = MessageScroller::new("chat", self.scroller.clone(), move |at, window, cx| {
            (rows.borrow_mut())(at, window, cx)
        });
        // Each row has its own room at the sides and below.
        let none = px(0.);
        let list = list
            .with_row_style(StyleRefinement::default().px(none).pb(none))
            .with_list_style(StyleRefinement::default().pt(u(30.)).pb(none));
        let below = v_flex()
            .w_full()
            .max_w(u(776.))
            .mx_auto()
            .px(u(28.))
            .pb(u(14.))
            .gap(u(8.))
            .children(self.notes(cx))
            .children(self.queue(cx))
            .children(self.files_found(cx))
            .children(self.commands_found(cx))
            .child(self.composer(window, cx))
            .child(self.below(cx));
        view.child(div().flex_1().min_h_0().w_full().child(list.size_full()))
            .child(below)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn replay_stops_at_the_snapshot_and_keeps_the_live_tail() {
        use contract_agent::{Timestamp, UserInput};

        let message = |seq, text: &str| {
            Followed::Item(SessionItem::Durable {
                seq,
                at: Timestamp(seq),
                event: SessionEvent::UserMessage {
                    input: UserInput::new(text),
                    queued: None,
                },
            })
        };
        let (send, items) = mpsc::channel(8);
        for item in [
            message(1, "before reconnect"),
            Followed::Start,
            message(2, "before reset"),
            Followed::Item(SessionItem::Reset),
            message(3, "history"),
            Followed::Item(SessionItem::Snapshot(None)),
            message(4, "live"),
        ] {
            send.try_send(item).unwrap();
        }
        drop(send);
        let (mut items, history) = replay(items).await.unwrap();
        let history = history.unwrap();
        assert!(history.is_complete);
        assert_eq!(history.sent, ["history"]);
        assert_eq!(history.message(3), Some(0));
        assert_eq!(items.try_recv().unwrap(), message(4, "live"));
    }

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

    #[test]
    fn what_is_typed_after_a_slash() {
        assert_eq!(command_query("/"), Some(""));
        assert_eq!(command_query("/summary"), Some("summary"));
        assert_eq!(
            command_query("/summary of the turn"),
            Some("summary of the turn")
        );
        // The `/` has to begin the text, and the command is one line.
        assert_eq!(command_query("look at /etc/hosts"), None);
        assert_eq!(command_query("read it\n/clear"), None);
        assert_eq!(command_query("/clear\nand then this"), None);
    }

    #[test]
    fn a_command_fits_by_its_words() {
        let command = Command {
            name: Some("chat.compact".into()),
            title: "Summarise the conversation for the model".into(),
            shortcut: None,
            action: contract_ui::Action::new("compact"),
        };
        // In any order and any case, in the title or in the name.
        assert!(fits(&command, ""));
        assert!(fits(&command, "summ"));
        assert!(fits(&command, "the conversation summarise"));
        assert!(fits(&command, "CHAT.COMPACT"));
        // Every word has to be in it.
        assert!(!fits(&command, "summarise the files"));
        assert!(!fits(&command, "plugin"));
    }
}
