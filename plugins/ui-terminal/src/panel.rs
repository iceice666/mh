//! The view in the bottom panel: a tab for each terminal of the agent, and the screen
//! of the one in front, which takes the keys and the mouse.

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use contract_agent::{AgentError, AgentService, SessionId, SessionListItem};
use contract_terminal::{
    RequestKey, TermSize, TerminalError, TerminalId, TerminalInfo, TerminalService,
};
use contract_ui::{Insert, UiShell};
use gpui::{
    AnyElement, App, Bounds, ClipboardItem, Context, ElementInputHandler, EntityInputHandler,
    FocusHandle, FontWeight, Global, InteractiveElement as _, IntoElement, KeyBinding,
    KeyDownEvent, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, NoAction,
    ParentElement as _, Pixels, Point, Render, Role, ScrollEvent, StatefulInteractiveElement as _,
    Styled as _, Task, UTF16Selection, Window, canvas, div, point, size,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Disableable as _, h_flex, v_flex};
use term_screen::alacritty::grid::Scroll;
use term_screen::alacritty::index::{Column, Point as GridPoint, Side};
use term_screen::alacritty::selection::{Selection, SelectionType};
use term_screen::alacritty::term::{TermMode, viewport_to_point};
use tokio::sync::mpsc;
use ui_native_api::look::{self, IconName, button, colors, icon, icon_button, u};
use ui_native_api::{Followed, on_runtime};

use crate::draw::{self, DEFAULT_SIZE, Metrics};
use crate::keys::{self, Mouse};
use crate::tab::{self, End, Event, RETRY, Tab};

pub type Sessions = mpsc::Receiver<Followed<SessionListItem, AgentError>>;

/// How often a terminal is asked for when the connection fails. Each time has the same
/// key, so that a call whose answer was lost does not open a second shell.
const OPEN_TRIES: usize = 4;

/// How many pieces of output one frame takes. More would keep the window from drawing.
const BATCH: usize = 32;

const NOT_EXPORTED: &str = "The server does not give a shell to its clients. The owner of the \
    server can add `terminal.service` to `export` of `[plugin.rpc-server]`.";

/// The name of the terminal for the key bindings of the app.
const KEY_CONTEXT: &str = "Terminal";

/// The keys that the window uses everywhere, to move between its parts and to copy.
/// In a terminal they belong to the program.
const KEYS_OF_THE_PROGRAM: [&str; 4] = ["tab", "shift-tab", "ctrl-c", "cmd-c"];

/// Says that the app has the bindings below. An app keeps its bindings for good, and
/// the view can be made many times.
struct KeysBound;

impl Global for KeysBound {}

/// Takes the keys of the program away from the window while a terminal has the
/// focus. gpui runs a binding before an element sees the key.
fn bind_keys(cx: &mut App) {
    if cx.has_global::<KeysBound>() {
        return;
    }
    cx.set_global(KeysBound);
    let unbound = |keys| KeyBinding::new(keys, NoAction, Some(KEY_CONTEXT));
    cx.bind_keys(KEYS_OF_THE_PROGRAM.map(unbound));
}

/// What the view needs from the other plugins.
#[derive(Clone)]
pub struct Services {
    pub plugin: mh_core::Context,
    pub agent: Arc<dyn AgentService>,
    pub terminals: Arc<dyn TerminalService>,
    pub shell: Arc<dyn UiShell>,
}

/// A tab, and the task that gives it what the Service says.
struct Shown {
    tab: Tab,
    _reader: Task<()>,
}

/// Where the screen was painted the last time.
#[derive(Clone, Copy)]
struct Area {
    origin: Point<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    /// The cells that fit. `None` when there is no room at all.
    size: Option<TermSize>,
}

/// Where the left button of the mouse went down. A selection starts there when the
/// mouse moves.
#[derive(Clone, Copy)]
struct Pressed {
    at: GridPoint,
    side: Side,
    kind: SelectionType,
}

pub struct Panel {
    services: Services,
    tabs: Vec<Shown>,
    /// The place of the tab in front.
    front: usize,
    /// The number in the name of the next tab.
    next: usize,
    /// `false` when the server keeps its terminals to itself.
    is_exported: bool,
    /// The Service has said which terminals run already.
    has_list: bool,
    /// Why the terminals that already run are not known.
    trouble: Option<String>,
    is_opening: bool,
    current: Option<SessionId>,
    /// The working directory of each session.
    dirs: HashMap<SessionId, PathBuf>,
    focus: FocusHandle,
    /// The next frame gives the keys to the terminal.
    wants_focus: bool,
    area: Option<Area>,
    /// The part of a line that the wheel has moved.
    wheel: f32,
    pressed: Option<Pressed>,
    /// The last cell that a program heard of while the user dragged.
    dragged: Option<(usize, usize)>,
    /// A text that an input method has not finished.
    marked: Option<String>,
    /// Asks for the terminals that already run. Another one takes its place when the
    /// window shows another server.
    list: Task<()>,
    _tasks: [Task<()>; 3],
}

fn button_code(button: MouseButton) -> Option<u8> {
    match button {
        MouseButton::Left => Some(0),
        MouseButton::Middle => Some(1),
        MouseButton::Right => Some(2),
        MouseButton::Navigate(_) => None,
    }
}

/// The keys for the clipboard: Command on macOS, and Control with Shift elsewhere,
/// where Control alone belongs to the program.
fn is_clipboard_key(modifiers: &Modifiers, is_mac: bool) -> bool {
    let wanted = match is_mac {
        true => Modifiers {
            platform: true,
            ..Modifiers::none()
        },
        false => Modifiers {
            control: true,
            shift: true,
            ..Modifiers::none()
        },
    };
    *modifiers == wanted
}

impl Panel {
    pub fn new(services: Services, mut sessions: Sessions, cx: &mut Context<Self>) -> Self {
        let read_sessions = cx.spawn(async move |this, cx| {
            let mut batch = Vec::new();
            while sessions.recv_many(&mut batch, 512).await > 0 {
                let applied = this.update(cx, |this: &mut Self, _| {
                    batch.drain(..).for_each(|item| this.session(item));
                });
                if applied.is_err() {
                    return;
                }
            }
        });
        let mut session = services.shell.session();
        let follow_current = cx.spawn(async move |this, cx| {
            loop {
                let id = session.borrow_and_update().clone();
                let shown = this.update(cx, |this: &mut Self, _| this.current = id);
                if shown.is_err() || session.changed().await.is_err() {
                    return;
                }
            }
        });
        // Another server has other terminals.
        let mut place = services.shell.place();
        let follow_place = cx.spawn(async move |this, cx| {
            while place.changed().await.is_ok() {
                let asked = this.update(cx, |this: &mut Self, cx| {
                    this.tabs.clear();
                    (this.front, this.next) = (0, 1);
                    this.ask_for_list(cx);
                    cx.notify();
                });
                if asked.is_err() {
                    return;
                }
            }
        });
        bind_keys(cx);
        let mut panel = Self {
            services,
            tabs: Vec::new(),
            front: 0,
            next: 1,
            is_exported: true,
            has_list: false,
            trouble: None,
            is_opening: false,
            current: None,
            dirs: HashMap::new(),
            focus: cx.focus_handle(),
            wants_focus: false,
            area: None,
            wheel: 0.0,
            pressed: None,
            dragged: None,
            marked: None,
            list: Task::ready(()),
            _tasks: [read_sessions, follow_current, follow_place],
        };
        panel.ask_for_list(cx);
        panel
    }

    fn session(&mut self, item: Followed<SessionListItem, AgentError>) {
        match item {
            Followed::Start => self.dirs.clear(),
            Followed::Item(SessionListItem::Session(info)) => {
                self.dirs.insert(info.id, info.cwd);
            }
            Followed::Item(SessionListItem::Removed(id)) => {
                self.dirs.remove(&id);
            }
            Followed::Item(SessionListItem::SnapshotEnd) | Followed::Failed(_) => {}
        }
    }

    /// Asks for the terminals that already run: shells live longer than windows and
    /// connections.
    fn ask_for_list(&mut self, cx: &mut Context<Self>) {
        (self.is_exported, self.has_list, self.trouble) = (true, false, None);
        let terminals = self.services.terminals.clone();
        let listed = on_runtime(&self.services.plugin, async move {
            loop {
                match terminals.list().await {
                    // The window can be there before the connection.
                    Err(TerminalError::Transport(_)) => tokio::time::sleep(RETRY).await,
                    listed => return listed,
                }
            }
        });
        self.list = cx.spawn(async move |this, cx| {
            // An error means that the plugin stops.
            let Ok(listed) = listed.await else {
                return;
            };
            let _ = this.update(cx, |this: &mut Self, cx| this.listed(listed, cx));
        });
    }

    fn listed(&mut self, listed: Result<Vec<TerminalInfo>, TerminalError>, cx: &mut Context<Self>) {
        match listed {
            Ok(all) => {
                self.has_list = true;
                for info in all {
                    self.add(info.id, info.size, cx);
                }
            }
            Err(TerminalError::NotExported(_)) => self.is_exported = false,
            Err(error) => self.trouble = Some(error.to_string()),
        }
        cx.notify();
    }

    /// Makes a tab for a terminal, and returns its place. A terminal has one tab only.
    fn add(&mut self, id: TerminalId, size: TermSize, cx: &mut Context<Self>) -> usize {
        if let Some(at) = self.place_of(&id) {
            return at;
        }
        let (tab, ends) = Tab::new(id.clone(), self.next, size);
        self.next += 1;
        let terminals = self.services.terminals.clone();
        let mut events = tab::connect(&self.services.plugin, terminals, id.clone(), ends);
        let reader = cx.spawn(async move |this, cx| {
            let mut batch: Vec<Event> = Vec::new();
            while events.recv_many(&mut batch, BATCH).await > 0 {
                let applied = this.update(cx, |this: &mut Self, cx| {
                    if let Some(at) = this.place_of(&id) {
                        let tab = &mut this.tabs[at].tab;
                        batch.drain(..).for_each(|event| tab.take(event));
                    }
                    cx.notify();
                });
                batch.clear();
                if applied.is_err() {
                    return;
                }
            }
        });
        self.tabs.push(Shown {
            tab,
            _reader: reader,
        });
        self.tabs.len() - 1
    }

    fn place_of(&self, id: &TerminalId) -> Option<usize> {
        self.tabs.iter().position(|shown| shown.tab.id == *id)
    }

    fn front(&self) -> Option<&Tab> {
        self.tabs.get(self.front).map(|shown| &shown.tab)
    }

    fn front_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.get_mut(self.front).map(|shown| &mut shown.tab)
    }

    /// Opens a shell in the working directory of the session on the screen.
    fn open(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.is_opening, true) {
            return;
        }
        let key = RequestKey(uuid::Uuid::new_v4().to_string());
        let size = self.area.and_then(|area| area.size).unwrap_or(DEFAULT_SIZE);
        let current = self.current.as_ref();
        let cwd = current.and_then(|id| self.dirs.get(id)).cloned();
        let (agent, terminals) = (self.services.agent.clone(), self.services.terminals.clone());
        let opened = on_runtime(&self.services.plugin, async move {
            let cwd = match cwd {
                Some(cwd) => cwd,
                // No session yet: where a new one would work. An agent without such
                // a directory still has the home directory of its user.
                None => match agent.list_directories(None).await {
                    Ok(listing) => listing.path,
                    Err(_) => PathBuf::from("~"),
                },
            };
            let mut tries = 1;
            loop {
                match terminals.open(cwd.clone(), size, key.clone()).await {
                    Err(TerminalError::Transport(_)) if tries < OPEN_TRIES => {
                        tries += 1;
                        tokio::time::sleep(RETRY).await;
                    }
                    opened => return opened,
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let Ok(opened) = opened.await else {
                return;
            };
            let _ = this.update(cx, |this: &mut Self, cx| {
                this.is_opening = false;
                match opened {
                    Ok(id) => {
                        this.front = this.add(id, size, cx);
                        this.wants_focus = true;
                    }
                    Err(TerminalError::NotExported(_)) => this.is_exported = false,
                    Err(error) => {
                        let text = format!("The terminal was not opened: {error}");
                        this.services.shell.notify(text);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Ends the shell of a tab, and takes the tab away when the Service has done it.
    fn close(&mut self, id: TerminalId, cx: &mut Context<Self>) {
        let is_gone = |shown: &Shown| shown.tab.id == id && shown.tab.end == Some(End::Gone);
        if self.tabs.iter().any(is_gone) {
            // Nothing to end.
            self.remove(&id, cx);
            return;
        }
        let (terminals, of) = (self.services.terminals.clone(), id.clone());
        let closed = on_runtime(
            &self.services.plugin,
            async move { terminals.close(of).await },
        );
        cx.spawn(async move |this, cx| {
            let Ok(closed) = closed.await else {
                return;
            };
            let _ = this.update(cx, |this: &mut Self, cx| match closed {
                Ok(()) => this.remove(&id, cx),
                Err(error) => {
                    let text = format!("The terminal was not closed: {error}");
                    this.services.shell.notify(text);
                }
            });
        })
        .detach();
    }

    fn remove(&mut self, id: &TerminalId, cx: &mut Context<Self>) {
        let Some(at) = self.place_of(id) else {
            return;
        };
        self.tabs.remove(at);
        if at < self.front {
            self.front -= 1;
        }
        self.front = self.front.min(self.tabs.len().saturating_sub(1));
        cx.notify();
    }

    /// Brings a tab to the front, and gives its terminal the keys.
    fn show(&mut self, id: &TerminalId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(at) = self.place_of(id) {
            self.front = at;
            (self.wheel, self.pressed, self.dragged) = (0.0, None, None);
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// Called while the screen is painted: the terminal in front gets the size that
    /// fits into the room.
    fn laid_out(&mut self, bounds: Bounds<Pixels>, metrics: &Metrics) {
        let (cell_width, line_height) = (metrics.cell_width, metrics.line_height);
        let room = bounds.size;
        let size = draw::fit(
            room.width.as_f32(),
            room.height.as_f32(),
            cell_width.as_f32(),
            line_height.as_f32(),
        );
        self.area = Some(Area {
            origin: bounds.origin,
            cell_width,
            line_height,
            size,
        });
        if let (Some(size), Some(tab)) = (size, self.front()) {
            tab.fit(size);
        }
    }

    /// The column and the line of the cell under the mouse, and whether the mouse is
    /// in the right half of the cell.
    fn cell(&self, position: Point<Pixels>) -> Option<(usize, usize, bool)> {
        let (area, tab) = (self.area?, self.front()?);
        let at = position - area.origin;
        let (width, height) = (area.cell_width.as_f32(), area.line_height.as_f32());
        let size = TermSize {
            columns: tab.screen.size.columns.min(u16::MAX as usize) as u16,
            lines: tab.screen.size.lines.min(u16::MAX as usize) as u16,
        };
        let (column, line) = draw::cell_at(at.x.as_f32(), at.y.as_f32(), width, height, size);
        Some((column, line, draw::is_right_half(at.x.as_f32(), width)))
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        // The keys belong to the input method until it is done with its text.
        if self.marked.is_some() {
            return;
        }
        let is_mac = cx.platform_info().is_mac();
        let Some(tab) = self.front_mut() else {
            return;
        };
        let key = &event.keystroke;
        let mode = *tab.screen.term.mode();
        let is_for_clipboard = is_clipboard_key(&key.modifiers, is_mac);
        let selected = match is_for_clipboard && key.key == "c" {
            true => tab.screen.term.selection_to_string(),
            false => None,
        };
        if is_for_clipboard && key.key == "v" {
            let text = cx.read_from_clipboard().and_then(|item| item.text());
            if let Some(text) = text {
                tab.typed(keys::paste(&text, mode));
            }
        } else if let Some(selected) = selected {
            cx.write_to_clipboard(ClipboardItem::new_string(selected));
        } else if let Some(bytes) = keys::bytes(key, mode) {
            // Without a selection, Control-C with Shift is Control-C.
            tab.typed(bytes);
        } else {
            // Text. It comes through the text input.
            return;
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        let Some((column, line, is_right)) = self.cell(event.position) else {
            return;
        };
        let Some(tab) = self.front_mut() else {
            return;
        };
        let mode = *tab.screen.term.mode();
        // With Shift the mouse belongs to the user, also in a program that wants it.
        if keys::wants_mouse(mode) && !event.modifiers.shift {
            if let Some(button) = button_code(event.button) {
                let report = keys::mouse(Mouse::Press(button), &event.modifiers, column, line);
                tab.send(report);
                self.dragged = Some((column, line));
            }
            return;
        }
        if event.button != MouseButton::Left {
            return;
        }
        let offset = tab.screen.term.grid().display_offset();
        let cell = GridPoint::new(line, Column(column));
        let at = viewport_to_point(offset, cell);
        let side = if is_right { Side::Right } else { Side::Left };
        // Two clicks take a word, three take a line.
        let kind = match event.click_count {
            0 | 1 => SelectionType::Simple,
            2 => SelectionType::Semantic,
            _ => SelectionType::Lines,
        };
        let whole = (kind != SelectionType::Simple).then(|| Selection::new(kind, at, side));
        tab.screen.term.selection = whole;
        self.pressed = Some(Pressed { at, side, kind });
        cx.notify();
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(button) = event.pressed_button else {
            return;
        };
        let Some((column, line, is_right)) = self.cell(event.position) else {
            return;
        };
        let (pressed, dragged) = (self.pressed, self.dragged);
        let Some(tab) = self.front_mut() else {
            return;
        };
        let mode = *tab.screen.term.mode();
        if let Some(from) = dragged {
            // The program hears of each cell once.
            if keys::wants_drags(mode)
                && from != (column, line)
                && let Some(button) = button_code(button)
            {
                let report = keys::mouse(Mouse::Drag(button), &event.modifiers, column, line);
                tab.send(report);
                self.dragged = Some((column, line));
            }
            return;
        }
        let Some(pressed) = pressed.filter(|_| button == MouseButton::Left) else {
            return;
        };
        let offset = tab.screen.term.grid().display_offset();
        let cell = GridPoint::new(line, Column(column));
        let at = viewport_to_point(offset, cell);
        let side = if is_right { Side::Right } else { Side::Left };
        let term = &mut tab.screen.term;
        match &mut term.selection {
            Some(selection) => selection.update(at, side),
            // The mouse has not left the place where it went down: still a click.
            None if (at, side) == (pressed.at, pressed.side) => return,
            None => {
                let mut selection = Selection::new(pressed.kind, pressed.at, pressed.side);
                selection.update(at, side);
                term.selection = Some(selection);
            }
        }
        cx.notify();
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let cell = self.cell(event.position);
        let was_reported = self.dragged.take().is_some();
        self.pressed = None;
        let Some(tab) = self.front_mut() else {
            return;
        };
        if was_reported {
            if let (Some((column, line, _)), Some(button)) = (cell, button_code(event.button)) {
                let report = keys::mouse(Mouse::Release(button), &event.modifiers, column, line);
                tab.send(report);
            }
            return;
        }
        // A selection without a cell is none.
        let term = &mut tab.screen.term;
        if term.selection.as_ref().is_some_and(Selection::is_empty) {
            term.selection = None;
        }
        cx.notify();
    }

    fn scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(area) = self.area else {
            return;
        };
        let moved = event.delta.pixel_delta(area.line_height).y / area.line_height;
        self.wheel += moved;
        let lines = self.wheel.trunc() as i32;
        if lines == 0 {
            return;
        }
        self.wheel -= lines as f32;
        let cell = self.cell(event.position);
        let Some(tab) = self.front_mut() else {
            return;
        };
        let mode = *tab.screen.term.mode();
        if keys::wants_mouse(mode) && !event.modifiers.shift {
            let Some((column, line, _)) = cell else {
                return;
            };
            let what = if lines > 0 {
                Mouse::WheelUp
            } else {
                Mouse::WheelDown
            };
            let report = keys::mouse(what, &event.modifiers, column, line);
            tab.send(report.repeat(lines.unsigned_abs() as usize));
        } else if mode.contains(TermMode::ALT_SCREEN) {
            // The other screen has no lines that scrolled away.
            if mode.contains(TermMode::ALTERNATE_SCROLL) {
                tab.send(keys::wheel_as_arrows(lines, mode));
            }
        } else {
            tab.screen.term.scroll_display(Scroll::Delta(lines));
            cx.notify();
        }
    }

    /// Gives the text that the user selected to the input of the conversation.
    fn add_to_conversation(&mut self, cx: &mut Context<Self>) {
        let text = self
            .front()
            .and_then(|tab| tab.screen.term.selection_to_string());
        if let Some(text) = text.filter(|text| !text.trim().is_empty()) {
            let session = self.current.clone();
            self.services.shell.insert(session, Insert::Text(text));
            if let Some(tab) = self.front_mut() {
                tab.screen.term.selection = None;
            }
            cx.notify();
        }
    }

    /// The line above the screen: the tabs and the buttons.
    fn bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let c = colors(cx);
        let tabs: Vec<AnyElement> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(at, shown)| {
                let tab = &shown.tab;
                let is_front = at == self.front;
                let (name, title) = (tab.name(), tab.title());
                let said = match title == name {
                    true => name.clone(),
                    false => format!("{name}, {title}"),
                };
                let id = tab.id.clone();
                let show = cx.listener(move |this: &mut Self, _, window, cx| {
                    this.show(&id, window, cx);
                });
                let id = tab.id.clone();
                let close = cx.listener(move |this: &mut Self, _, _, cx| {
                    this.close(id.clone(), cx);
                });
                let open = Button::new(("tab", tab.number))
                    .ghost()
                    .role(Role::Tab)
                    .aria_selected(is_front)
                    .accessibility_label(said)
                    .h(u(26.))
                    .pl(u(8.))
                    // The button that closes the tab is over this part of it.
                    .pr(u(26.))
                    .child(
                        div()
                            .max_w(u(220.))
                            .truncate()
                            .text_size(u(12.))
                            .child(title),
                    );
                let open = match (is_front, tab.is_live()) {
                    (true, _) => open.bg(c.tab).font_weight(FontWeight::MEDIUM),
                    (false, true) => open.text_color(c.second),
                    (false, false) => open.text_color(c.muted),
                };
                let cross = icon(IconName::X, 12.).text_color(c.muted);
                let close = icon_button(("close", tab.number), cross, format!("Close {name}"))
                    .size(u(20.))
                    .on_click(close);
                h_flex()
                    .relative()
                    .flex_none()
                    .child(open.on_click(show))
                    .child(div().absolute().right(u(3.)).top(u(3.)).child(close))
                    .into_any_element()
            })
            .collect();
        let new = cx.listener(|this: &mut Self, _, _, cx| this.open(cx));
        let new = icon_button("new", icon(IconName::Plus, 14.), "New terminal")
            .size(u(26.))
            .disabled(self.is_opening)
            .on_click(new);
        let selection = self
            .front()
            .and_then(|tab| tab.screen.term.selection.as_ref());
        let add = selection.is_some().then(|| {
            let add = cx.listener(|this: &mut Self, _, _, cx| this.add_to_conversation(cx));
            button("add", "Add to conversation").h(u(24.)).on_click(add)
        });
        h_flex()
            .w_full()
            .flex_none()
            .h(u(36.))
            .px(u(8.))
            .gap(u(4.))
            .border_b_1()
            .border_color(c.line)
            .child(
                h_flex()
                    .id("tabs")
                    .role(Role::TabList)
                    .aria_label("Terminals")
                    .min_w_0()
                    .gap(u(4.))
                    .overflow_x_scroll()
                    .children(tabs),
            )
            .child(new)
            .child(div().flex_1())
            .children(add)
    }

    /// The screen of the tab in front.
    fn screen(&self, tab: &Tab, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let metrics = draw::metrics(window, cx);
        let frame = draw::frame(&tab.screen, draw::colors(cx));
        let (entity, focus) = (cx.entity(), self.focus.clone());
        let marked = self.marked.clone();
        let paint = move |bounds: Bounds<Pixels>, (), window: &mut Window, cx: &mut App| {
            entity.update(cx, |panel, _| panel.laid_out(bounds, &metrics));
            // The text input, which an input method also uses.
            let input = ElementInputHandler::new(bounds, entity.clone());
            window.handle_input(&focus, input, cx);
            let is_focused = focus.is_focused(window);
            draw::paint(
                bounds,
                &frame,
                &metrics,
                marked.as_deref(),
                is_focused,
                window,
                cx,
            );
        };
        let up = |button| (button, cx.listener(Self::mouse_up));
        let [left, middle, right] = [
            up(MouseButton::Left),
            up(MouseButton::Middle),
            up(MouseButton::Right),
        ];
        div()
            .id("screen")
            .flex_1()
            .min_h_0()
            .w_full()
            .px(u(12.))
            .py(u(8.))
            .track_focus(&self.focus)
            .key_context(KEY_CONTEXT)
            .role(Role::Terminal)
            .aria_label(draw::text(&tab.screen))
            .on_key_down(cx.listener(Self::key_down))
            .on_any_mouse_down(cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(left.0, left.1)
            .on_mouse_up(middle.0, middle.1)
            .on_mouse_up(right.0, right.1)
            .on_scroll(cx.listener(Self::scroll))
            .child(canvas(|_, _, _| (), paint).size_full())
            .into_any_element()
    }

    /// What the view says where no screen is.
    fn message(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let text = match (&self.trouble, self.has_list) {
            (Some(trouble), _) => format!("The terminals of the agent are not known: {trouble}"),
            (None, false) => "Looking for the terminals of the agent.".to_string(),
            (None, true) => "No terminal is open.".to_string(),
        };
        // The room is measured also without a terminal, so that the first one starts
        // with the size that fits.
        let (entity, metrics) = (cx.entity(), draw::metrics(window, cx));
        let measure = move |bounds: Bounds<Pixels>, (), _: &mut Window, cx: &mut App| {
            entity.update(cx, |panel, _| panel.laid_out(bounds, &metrics));
        };
        let line = look::notice(text.clone(), cx)
            .id("empty")
            .role(Role::Status)
            .aria_label(text);
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .px(u(12.))
            .py(u(8.))
            .child(canvas(|_, _, _| (), measure).size_full())
            .child(line.absolute().top_0().left_0())
            .into_any_element()
    }
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_exported {
            return look::notice(NOT_EXPORTED, cx)
                .id("not-exported")
                .role(Role::Status)
                .aria_label(NOT_EXPORTED)
                .into_any_element();
        }
        if std::mem::take(&mut self.wants_focus) {
            window.focus(&self.focus, cx);
        }
        let state = self.front().and_then(|tab| {
            let state = tab.state()?;
            let color = match tab.is_live() {
                true => colors(cx).red,
                false => colors(cx).muted,
            };
            let said = format!("{}: {state}", tab.name());
            let line = div().id("state").role(Role::Status).aria_label(said);
            Some(
                line.flex_none()
                    .px(u(12.))
                    .pt(u(8.))
                    .text_size(u(12.))
                    .text_color(color)
                    .child(state),
            )
        });
        let body = match self.tabs.get(self.front) {
            Some(shown) => self.screen(&shown.tab, window, cx),
            None => self.message(window, cx),
        };
        v_flex()
            .size_full()
            .min_w_0()
            .child(self.bar(cx))
            .children(state)
            .child(body)
            .into_any_element()
    }
}

/// The text input of the terminal. A terminal has no text that the system could read
/// or change: what arrives goes to the program.
impl EntityInputHandler for Panel {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let marked = self.marked.as_ref()?;
        Some(0..marked.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    fn paste(&mut self, item: ClipboardItem, _: &mut Window, cx: &mut Context<Self>) {
        if let (Some(text), Some(tab)) = (item.text(), self.front_mut()) {
            let mode = *tab.screen.term.mode();
            tab.typed(keys::paste(&text, mode));
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = None;
        if let Some(tab) = self.front_mut() {
            tab.typed(text.as_bytes().to_vec());
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        new_text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The program gets the text when the input method is done with it.
        self.marked = Some(new_text.to_string()).filter(|text| !text.is_empty());
        cx.notify();
    }

    /// The place of the cursor, where the input method shows its choices.
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (area, tab) = (self.area?, self.front()?);
        let (line, column) = draw::cursor(&tab.screen)?;
        let (width, height) = (area.cell_width, area.line_height);
        let origin = element_bounds.origin + point(width * column as f32, height * line as f32);
        Some(Bounds::new(origin, size(width, height)))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}
