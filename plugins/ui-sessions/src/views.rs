//! The three views of the plugin.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use contract_agent::{
    AgentError, AgentService, MAX_HITS, Outcome, SearchCursor, SearchHit, SessionId, SessionInfo,
    SessionListItem, Speaker, Timestamp,
};
use contract_remote::{ConnectionName, Connections};
use contract_ui::{Alert, AlertKind, Insert, UiShell};
use gpui::{
    Anchor, AnyElement, App, AppContext as _, ClipboardItem, Context, Div, Entity, FontWeight,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Pixels, Render, Role,
    SharedString, Size, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    WeakEntity, Window, div, px, size,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_component::{Sizable as _, VirtualListScrollHandle, h_flex, v_flex, v_virtual_list};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use ui_native_api::look::{
    self, Busy, IconName, button, colors, dot, field, icon, icon_button, segment, settings,
    short_path, shortcut, u,
};
use ui_native_api::{Followed, on_runtime};

use crate::list::{self, Filter, List, Mark, Row, Seen};
use crate::{ARCHIVED, NEW, SEARCH, SERVERS, SETTINGS};

pub type Items = mpsc::Receiver<Followed<SessionListItem, AgentError>>;

/// The key of this plugin in the state of the window.
const STATE: &str = "sessions";

/// The heights of the rows, in the pixels of the pictures. The list needs them before
/// it draws a row.
const GROUP: f32 = 27.0;
const SESSION: f32 = 48.0;
/// A session below another one.
const CHILD: f32 = 29.0;
/// Above a directory, and above the way to the archived sessions.
const GAP: f32 = 16.0;

/// What the list keeps between two starts of the window.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    seen: HashMap<SessionId, Seen>,
    /// The directories whose sessions are hidden.
    closed: Vec<PathBuf>,
}

fn kept(shell: &Arc<dyn UiShell>) -> Kept {
    let kept = shell.state(STATE);
    kept.and_then(|kept| serde_json::from_value(kept).ok())
        .unwrap_or_default()
}

fn now() -> Timestamp {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Timestamp(since.as_millis() as u64)
}

/// Gives the items of the list to a view, many at a time.
fn read<V: 'static>(
    mut items: Items,
    cx: &mut Context<V>,
    apply: fn(&mut V, Followed<SessionListItem, AgentError>, &mut Context<V>),
    done: fn(&mut V, &mut Context<V>),
) -> Task<()> {
    cx.spawn(async move |this, cx| {
        let mut batch = Vec::new();
        while items.recv_many(&mut batch, 512).await > 0 {
            let applied = this.update(cx, |this: &mut V, cx| {
                batch.drain(..).for_each(|item| apply(this, item, cx));
                done(this, cx);
            });
            if applied.is_err() {
                return;
            }
        }
    })
}

/// The selection or the settings of the window changed.
fn on_change<T: Send + Sync + 'static>(
    mut value: watch::Receiver<T>,
    cx: &mut Context<Sessions>,
) -> Task<()> {
    cx.spawn(async move |this, cx| {
        while value.changed().await.is_ok() {
            if this.update(cx, Sessions::selection).is_err() {
                return;
            }
        }
    })
}

/// Follows the session that the user looks at.
fn follow_current<V: 'static>(
    shell: &Arc<dyn UiShell>,
    cx: &mut Context<V>,
    set: fn(&mut V, Option<SessionId>, &mut Context<V>),
) -> Task<()> {
    let mut session = shell.session();
    cx.spawn(async move |this, cx| {
        loop {
            let id = session.borrow_and_update().clone();
            let shown = this.update(cx, |this: &mut V, cx| set(this, id, cx));
            if shown.is_err() || session.changed().await.is_err() {
                return;
            }
        }
    })
}

/// What the three views do with a session.
#[derive(Clone)]
pub struct Calls {
    pub plugin: mh_core::Context,
    pub agent: Arc<dyn AgentService>,
    pub shell: Arc<dyn UiShell>,
}

impl Calls {
    /// Runs a call. The user hears when it fails.
    fn run<F>(&self, what: &'static str, call: impl FnOnce(Arc<dyn AgentService>) -> F)
    where
        F: Future<Output = Result<(), AgentError>> + Send + 'static,
    {
        let (call, shell) = (call(self.agent.clone()), self.shell.clone());
        drop(on_runtime(&self.plugin, async move {
            if let Err(error) = call.await {
                shell.notify(format!("The session was not {what}: {error}"));
            }
        }));
    }

    fn rename(&self, session: SessionId, title: String) {
        let title = Some(title.trim().to_string()).filter(|title| !title.is_empty());
        self.run("renamed", move |agent| async move {
            agent.rename_session(session, title).await
        });
    }

    fn archive(&self, session: SessionId, archived: bool) {
        let what = if archived { "archived" } else { "restored" };
        self.run(what, move |agent| async move {
            agent.set_archived(session, archived).await
        });
    }

    fn delete(&self, session: SessionId) {
        self.run("deleted", move |agent| async move {
            agent.delete_session(session).await
        });
    }
}

/// A name that the user is typing.
struct Renaming {
    session: SessionId,
    input: Entity<InputState>,
    _on_input: Subscription,
}

impl Renaming {
    /// `done` gets the new name, or `None` when the user gave up.
    fn start<V: 'static>(
        info: &SessionInfo,
        window: &mut Window,
        cx: &mut Context<V>,
        done: fn(&mut V, Option<String>, &mut Context<V>),
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Name of the session"));
        input.update(cx, |input, cx| {
            input.set_value(list::title(info), window, cx);
            input.focus(window, cx);
        });
        let on_input = cx.subscribe(
            &input,
            move |this, input, event: &InputEvent, cx| match event {
                InputEvent::PressEnter { .. } => {
                    let name = input.read(cx).value().to_string();
                    done(this, Some(name), cx);
                }
                InputEvent::Blur => done(this, None, cx),
                _ => {}
            },
        );
        Self {
            session: info.id.clone(),
            input,
            _on_input: on_input,
        }
    }
}

pub struct Sessions {
    calls: Calls,
    list: List,
    rows: Vec<Row>,
    current: Option<SessionId>,
    /// A selected session can be kept open behind the inbox. Leave new
    /// activity unread until its conversation is actually visible.
    workspace: watch::Receiver<String>,
    error: Option<String>,
    filter: Filter,
    search: Entity<InputState>,
    /// The messages that have the words of the search, the newest first.
    hits: Vec<SearchHit>,
    /// Where the messages go on. `None` when all of them are here.
    more: Option<SearchCursor>,
    /// The number of the newest search. Answers to older ones are dropped.
    round: u64,
    closed: HashSet<PathBuf>,
    renaming: Option<Renaming>,
    /// The session that the user is asked about once more.
    deleting: Option<SessionId>,
    /// The servers that the client knows. `None` when the agent is in this process.
    servers: Option<Arc<dyn Connections>>,
    /// The place that the list and what it keeps belong to.
    place: String,
    placed: watch::Receiver<String>,
    /// The home directory on the machine of the agent, for short paths.
    home: Option<PathBuf>,
    scroll: VirtualListScrollHandle,
    _tasks: [Task<()>; 7],
    _on_search: Subscription,
}

impl Sessions {
    pub fn new(
        calls: Calls,
        servers: Option<Arc<dyn Connections>>,
        items: Items,
        mut searches: mpsc::UnboundedReceiver<()>,
        workspace: watch::Receiver<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let shell = calls.shell.clone();
        let placed = shell.place();
        let place = placed.borrow().clone();
        let kept = kept(&shell);
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search sessions"));
        let on_search = cx.subscribe(&search, |this: &mut Self, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.refresh(cx);
                this.look(cx);
            }
        });
        let focus = cx.spawn_in(window, async move |this, cx| {
            while searches.recv().await.is_some() {
                let focused = this.update_in(cx, |this: &mut Self, window, cx| {
                    this.search.update(cx, |input, cx| input.focus(window, cx));
                });
                if focused.is_err() {
                    return;
                }
            }
        });
        let tasks = [
            read(items, cx, Self::apply, Self::refresh),
            follow_current(&shell, cx, |this, id, cx| {
                this.current = id;
                this.selection(cx);
            }),
            focus,
            on_change(workspace.clone(), cx),
            on_change(shell.place(), cx),
            // The buttons show the shortcuts.
            on_change(shell.prefs(), cx),
            match &servers {
                Some(servers) => on_change(servers.current(), cx),
                None => Task::ready(()),
            },
        ];
        Self {
            calls,
            list: {
                let mut list = List::default();
                list.seen = kept.seen;
                list
            },
            rows: Vec::new(),
            current: None,
            workspace,
            error: None,
            filter: Filter::All,
            search,
            hits: Vec::new(),
            more: None,
            round: 0,
            closed: kept.closed.into_iter().collect(),
            renaming: None,
            deleting: None,
            servers,
            place,
            placed,
            home: None,
            scroll: VirtualListScrollHandle::new(),
            _tasks: tasks,
            _on_search: on_search,
        }
    }

    /// The window shows another server: the list starts again, with what was kept for
    /// that server. Before anything else is read or written, so that nothing of one
    /// server gets to the other.
    fn follow_place(&mut self) -> bool {
        let place = self.placed.borrow().clone();
        if place == self.place {
            return false;
        }
        self.place = place;
        // The messages that were found are on the other server.
        (self.hits, self.more) = (Vec::new(), None);
        self.round += 1;
        let kept = kept(&self.calls.shell);
        self.list = List::default();
        self.list.seen = kept.seen;
        self.closed = kept.closed.into_iter().collect();
        (self.renaming, self.deleting, self.error) = (None, None, None);
        self.home = None;
        true
    }

    /// Asks where the home directory is on the machine of the agent.
    fn ask_home(&self, cx: &mut Context<Self>) {
        let agent = self.calls.agent.clone();
        let listing = on_runtime(&self.calls.plugin, async move {
            agent.list_directories(Some(PathBuf::from("~"))).await
        });
        let place = self.place.clone();
        cx.spawn(async move |this, cx| {
            // Without an answer the paths are only longer.
            if let Ok(Ok(listing)) = listing.await {
                let _ = this.update(cx, |this: &mut Self, cx| {
                    if this.place == place {
                        this.home = Some(listing.path);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    /// Looks for the words of the search in what was said in all sessions. The titles
    /// and the directories are compared here, without the agent.
    fn look(&mut self, cx: &mut Context<Self>) {
        self.round += 1;
        self.more = None;
        let words = self.search.read(cx).value().trim().to_string();
        if words.is_empty() {
            self.hits.clear();
            self.refresh(cx);
            return;
        }
        // What was found for the words before stays until the answer is there.
        self.ask(words, None, cx);
    }

    /// Asks for the messages after the ones that are here.
    fn look_for_more(&mut self, cx: &mut Context<Self>) {
        let words = self.search.read(cx).value().trim().to_string();
        if let Some(after) = self.more.take() {
            self.ask(words, Some(after), cx);
        }
    }

    fn ask(&mut self, words: String, after: Option<SearchCursor>, cx: &mut Context<Self>) {
        let (round, agent, is_first) = (self.round, self.calls.agent.clone(), after.is_none());
        let page = on_runtime(&self.calls.plugin, async move {
            agent.search(words, after, MAX_HITS).await
        });
        cx.spawn(async move |this, cx| {
            let page = page.await;
            let _ = this.update(cx, |this: &mut Self, cx| {
                if this.round != round {
                    return;
                }
                if is_first {
                    this.hits.clear();
                }
                // An error is the same as nothing: the sessions with a fitting title
                // are still there.
                if let Ok(Ok(page)) = page {
                    this.hits.extend(page.hits);
                    this.more = page.next;
                }
                this.refresh(cx);
            });
        })
        .detach();
    }

    fn switch(&mut self, name: ConnectionName, cx: &mut Context<Self>) {
        let Some(servers) = self.servers.clone() else {
            return;
        };
        let switched = on_runtime(
            &self.calls.plugin,
            async move { servers.switch(name).await },
        );
        cx.spawn(async move |this, cx| {
            if let Ok(Err(error)) = switched.await {
                let _ = this.update(cx, |this: &mut Self, cx| {
                    this.error = Some(error.to_string());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// The machine of the agent. With a client of servers, a click lists the others.
    fn machine(&self, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let line = |name: IconName, title: String, about: String| {
            let texts = v_flex()
                .flex_1()
                .min_w_0()
                .text_size(u(13.))
                .line_height(gpui::relative(1.25))
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .truncate()
                        .child(title),
                )
                .child(
                    div()
                        .text_size(u(11.))
                        .text_color(c.muted)
                        .truncate()
                        .child(about),
                );
            h_flex()
                .w_full()
                .min_w_0()
                .gap(u(8.))
                .child(icon(name, 15.))
                .child(texts)
        };
        let Some(servers) = self.servers.clone() else {
            let name = self.calls.shell.machine();
            return line(IconName::Monitor, name.clone(), "Local agent".into())
                .id("machine")
                .role(Role::Status)
                .aria_label(format!("{name}, local agent"))
                .h(u(36.))
                .px(u(8.))
                .into_any_element();
        };
        let current = servers.current().borrow().clone();
        let known = servers.list();
        let url = known.iter().find(|server| server.name == current);
        let url = url.map(|server| server.url.clone()).unwrap_or_default();
        let content = line(IconName::Server, current.to_string(), url)
            .child(icon(IconName::ChevronsUpDown, 13.).text_color(c.muted));
        let button = look::row(
            "server",
            format!("Server {current}, switch"),
            false,
            content,
        );
        let (list, to) = (cx.weak_entity(), self.calls.shell.clone());
        let menu = button.h(u(36.)).dropdown_menu_with_anchor(
            Anchor::BottomLeft,
            move |mut menu, _, _| {
                for server in servers.list() {
                    let (list, name) = (list.clone(), server.name.clone());
                    let item = PopupMenuItem::new(name.to_string()).checked(name == current);
                    menu = menu.item(item.on_click(move |_, _, cx| {
                        let name = name.clone();
                        let _ = list.update(cx, |list, cx| list.switch(name, cx));
                    }));
                }
                let to = to.clone();
                let manage = PopupMenuItem::new("Add or remove servers");
                menu.separator()
                    .item(manage.on_click(move |_, _, _| to.reveal(SERVERS)))
            },
        );
        menu.into_any_element()
    }

    fn apply(&mut self, item: Followed<SessionListItem, AgentError>, cx: &mut Context<Self>) {
        self.follow_place();
        match item {
            Followed::Start => {
                self.error = None;
                self.list.start();
                if self.home.is_none() {
                    self.ask_home(cx);
                }
            }
            Followed::Failed(error) => self.error = Some(error.to_string()),
            Followed::Item(SessionListItem::Session(session)) => {
                let (id, title) = (session.id.clone(), list::title(&session));
                if let Some(kind) = self.list.set(session) {
                    // Nothing of the conversation: it can show on a locked screen.
                    let body = match kind {
                        AlertKind::NeedsYou => "A call waits for your answer.",
                        AlertKind::Done => "The turn is done.",
                        AlertKind::Failed => "The turn failed.",
                    };
                    self.calls.shell.alert(Alert {
                        kind,
                        session: id,
                        title,
                        body: body.to_string(),
                    });
                }
            }
            Followed::Item(SessionListItem::SnapshotEnd) => {
                let was_live = self.list.is_live();
                self.list.end();
                // The session of the last time can be gone. Only at the start: later, a
                // session that was just made can be on the screen before it is in
                // the list.
                let is_gone = |id: &SessionId| self.list.get(id).is_none();
                if !was_live && self.current.as_ref().is_some_and(is_gone) {
                    self.calls.shell.show_session(None);
                }
            }
            Followed::Item(SessionListItem::Removed(session)) => {
                self.list.remove(&session);
                // Somebody deleted it, here or on another client.
                if self.current.as_ref() == Some(&session) {
                    self.calls.shell.show_session(None);
                }
            }
        }
    }

    fn mark_seen(&mut self) -> bool {
        *self.workspace.borrow() == "chat"
            && self.current.as_ref().is_some_and(|id| self.list.look(id))
    }

    /// The highlight is drawn from `current`. Switching between sessions that
    /// were already read need not rebuild the rows or serialize all seen marks.
    fn selection(&mut self, cx: &mut Context<Self>) {
        if *self.placed.borrow() != self.place {
            self.refresh(cx);
        } else if self.mark_seen() {
            self.rebuild(cx);
        } else {
            cx.notify();
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.follow_place() {
            self.look(cx);
        }
        self.mark_seen();
        self.rebuild(cx);
    }

    /// Makes the rows again, and keeps what the next window needs.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().to_string();
        self.rows = self.list.rows(self.filter, &query, &self.closed);
        let kept = Kept {
            seen: self.list.seen.clone(),
            closed: self.closed.iter().cloned().collect(),
        };
        if let Ok(kept) = serde_json::to_value(kept) {
            self.calls.shell.set_state(STATE, kept);
        }
        cx.notify();
    }

    fn renamed(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        if let (Some(renaming), Some(name)) = (self.renaming.take(), name) {
            self.calls.rename(renaming.session, name);
        }
        cx.notify();
    }

    /// What the user can do with a session, for the button of its row and for a click
    /// with the other mouse button.
    fn menu(
        &self,
        info: &SessionInfo,
        cx: &mut Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static + use<>
    {
        let (this, info, calls) = (cx.weak_entity(), info.clone(), self.calls.clone());
        move |menu, _, _| {
            let id = info.id.clone();
            let rename = {
                let (this, info) = (this.clone(), info.clone());
                move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                    let _ = this.update(cx, |this, cx| {
                        this.deleting = None;
                        this.renaming = Some(Renaming::start(&info, window, cx, Self::renamed));
                        cx.notify();
                    });
                }
            };
            let archive = {
                let (calls, id) = (calls.clone(), id.clone());
                move |_: &gpui::ClickEvent, _: &mut Window, _: &mut App| {
                    calls.archive(id.clone(), true);
                }
            };
            let delete = {
                let (this, id) = (this.clone(), id.clone());
                move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                    let _ = this.update(cx, |this, cx| {
                        this.renaming = None;
                        this.deleting = Some(id.clone());
                        cx.notify();
                    });
                }
            };
            let copy = {
                let id = id.clone();
                move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                    cx.write_to_clipboard(ClipboardItem::new_string(id.to_string()));
                }
            };
            // A session below another one goes with that one.
            let is_top = info.parent.is_none();
            menu.item(
                PopupMenuItem::new("Rename")
                    .icon(IconName::Pencil)
                    .on_click(rename),
            )
            .item(
                PopupMenuItem::new("Archive")
                    .icon(IconName::Archive)
                    .disabled(!is_top)
                    .on_click(archive),
            )
            .item(
                PopupMenuItem::new("Delete")
                    .icon(IconName::Trash)
                    .disabled(!is_top)
                    .on_click(delete),
            )
            .separator()
            .item(
                PopupMenuItem::new("Copy the id")
                    .icon(IconName::Copy)
                    .on_click(copy),
            )
        }
    }

    /// The heading of a directory. A click hides its sessions.
    fn group(&self, at: usize, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let Row::Group {
            dir,
            title,
            count,
            is_open,
        } = row
        else {
            unreachable!("the caller has looked");
        };
        let c = colors(cx);
        let toggle = {
            let dir = dir.clone();
            cx.listener(move |this: &mut Self, _, _, cx| {
                if !this.closed.remove(&dir) {
                    this.closed.insert(dir.clone());
                }
                this.refresh(cx);
            })
        };
        let (state, arrow) = match is_open {
            true => ("open", IconName::ChevronDown),
            false => ("closed", IconName::ChevronRight),
        };
        let path = short_path(dir, self.home.as_deref());
        let about = match is_open {
            true => path.clone(),
            false => count.to_string(),
        };
        let content = h_flex()
            .w_full()
            .min_w_0()
            .gap(u(6.))
            .text_size(u(12.))
            .text_color(c.muted)
            .child(icon(arrow, 12.))
            .child(
                div()
                    .min_w_0()
                    .max_w(u(140.))
                    .truncate()
                    .text_color(c.second)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title.clone()),
            )
            .child(
                // The end of a path says more than its start.
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis_start()
                    .text_size(u(11.))
                    .text_right()
                    .child(about),
            );
        let name = format!("Directory {title}, {count} sessions, {state}");
        let heading = look::row(("group", at), name, false, content)
            .flex_1()
            .h(u(26.))
            .px(u(6.))
            .tooltip(path)
            .on_click(toggle);
        let new = {
            let (shell, dir) = (self.calls.shell.clone(), dir.clone());
            let new = icon_button(
                ("new-in", at),
                icon(IconName::Plus, 13.),
                format!("New session in {title}"),
            );
            new.size(u(20.)).on_click(move |_, _, _| {
                shell.show_session(None);
                shell.insert(None, Insert::Directory(dir.clone()));
            })
        };
        h_flex()
            .w_full()
            .gap(u(2.))
            .pr(u(6.))
            .child(heading)
            .child(new)
            .into_any_element()
    }

    /// The question before a session is deleted, in the place of its row.
    fn question(&self, at: usize, info: &SessionInfo, cx: &mut Context<Self>) -> AnyElement {
        let title = list::title(info);
        let id = info.id.clone();
        let delete = cx.listener(move |this: &mut Self, _, _, cx| {
            this.deleting = None;
            this.calls.delete(id.clone());
            cx.notify();
        });
        let keep = cx.listener(|this: &mut Self, _, _, cx| {
            this.deleting = None;
            cx.notify();
        });
        let small = |button: Button| button.h(u(24.)).px(u(8.));
        let yes = small(button(("delete", at), "Delete").danger());
        let no = small(button(("keep", at), "Keep"));
        h_flex()
            .w_full()
            .h(u(32.))
            .gap(u(6.))
            .pl(u(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(format!("Delete {title}?")),
            )
            .child(
                yes.accessibility_label(format!("Delete {title} for good"))
                    .on_click(delete),
            )
            .child(
                no.accessibility_label(format!("Keep {title}"))
                    .on_click(keep),
            )
            .into_any_element()
    }

    fn session(
        &self,
        at: usize,
        info: &SessionInfo,
        depth: usize,
        mark: Mark,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(renaming) = self.renaming.as_ref().filter(|r| r.session == info.id) {
            let input = field(&renaming.input, 30.).aria_label("Name of the session");
            return h_flex().w_full().child(input).into_any_element();
        }
        if self.deleting.as_ref() == Some(&info.id) {
            return self.question(at, info, cx);
        }

        let c = colors(cx);
        let title = list::title(info);
        // A session in a worktree is under its repository, so the row says where it is.
        let tree = (info.cwd != info.project).then(|| list::dir_title(&info.cwd));
        let name = match &tree {
            Some(tree) => format!("{title}, in the worktree {tree}"),
            None => title.clone(),
        };
        let name = match mark.text() {
            Some(mark) => format!("{name}, {mark}"),
            None => name,
        };
        let is_picked =
            *self.workspace.borrow() == "chat" && self.current.as_ref() == Some(&info.id);
        let weight = match mark {
            Mark::Unread => FontWeight::SEMIBOLD,
            _ if is_picked || mark == Mark::NeedsYou => FontWeight::MEDIUM,
            _ => FontWeight::NORMAL,
        };
        let is_child = depth > 0;
        // Which agent works there is not clear from the task.
        let shown = match is_child {
            true => format!("{} \u{b7} {title}", info.agent),
            false => title.clone(),
        };
        let heading = div()
            .w_full()
            .min_w_0()
            .truncate()
            .text_color(if is_picked {
                c.accent
            } else if is_child {
                c.soft
            } else {
                c.text
            })
            .text_size(u(if is_child { 12. } else { 13. }))
            .line_height(u(18.))
            .font_weight(weight)
            .child(shown);
        let status = h_flex().flex_none().gap(u(5.)).text_size(u(11.));
        let status = match mark {
            Mark::NeedsYou => status
                .text_color(c.amber_text)
                .font_weight(FontWeight::SEMIBOLD)
                .child(dot(6., c.amber))
                .child(self.list.wants(info)),
            Mark::Running => status
                .text_color(c.accent)
                .child(Busy::new(("running", at), 10.).color(c.accent))
                .child("Running"),
            Mark::Failed => status
                .text_color(c.red)
                .child(icon(IconName::X, 11.))
                .child("Failed"),
            Mark::Unread => status
                .text_color(c.blue_text)
                .child(dot(6., c.blue))
                .child("Unread"),
            Mark::None if is_child => status,
            Mark::None => status.child(match info.outcome {
                Some(Outcome::Completed) => "Completed",
                Some(Outcome::Cancelled) => "Cancelled",
                Some(Outcome::Failed) => "Failed",
                None => "Idle",
            }),
        };
        let content = match is_child {
            true => h_flex()
                .w_full()
                .min_w_0()
                .gap(u(6.))
                .child(heading.flex_1())
                .children(tree.map(|_| icon(IconName::GitBranch, 11.).text_color(c.muted)))
                .child(status),
            false => {
                let details = h_flex()
                    .w_full()
                    .min_w_0()
                    .gap(u(6.))
                    .text_size(u(11.))
                    .line_height(u(15.))
                    .text_color(c.second)
                    .child(status)
                    .child(format!("\u{b7} {}", list::ago(info.active_at, now())))
                    .children(tree.map(|tree| {
                        h_flex()
                            .min_w_0()
                            .gap(u(3.))
                            .child(icon(IconName::GitBranch, 11.))
                            .child(div().min_w_0().truncate().child(tree))
                    }));
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(u(1.))
                    .child(heading)
                    .child(details)
            }
        };
        let group = SharedString::from(format!("session-{at}"));
        // Make room for the menu without covering a status or a long title.
        let content = content.group_hover(group.clone(), |style| style.pr(u(20.)));
        let id = info.id.clone();
        let show = cx.listener(move |this: &mut Self, _, _, _| {
            this.calls.shell.show_session(Some(id.clone()));
        });
        let row = look::row(("session", at), name, is_picked, content);
        let row = match is_child {
            true => row.h(u(CHILD - 1.)).pl(u(12. + 14. * depth as f32)),
            false => row.h(u(SESSION - 2.)).px(u(11.)),
        };
        let more = icon_button(
            ("more", at),
            icon(IconName::Ellipsis, 13.),
            format!("Actions for {title}"),
        );
        let more = more.size(u(22.)).dropdown_menu(self.menu(info, cx));
        div()
            .id(("row", at))
            .group(group.clone())
            .relative()
            .w_full()
            .child(row.on_click(show))
            .child(
                h_flex()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(u(5.))
                    .opacity(0.)
                    .group_hover(group, |style| style.opacity(1.))
                    .child(more),
            )
            .context_menu(self.menu(info, cx))
            .into_any_element()
    }

    /// The messages with the words of the search, under the sessions. `None` when
    /// there is none. A click on one shows it in its session.
    fn found(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let c = colors(cx);
        let hit = |(at, hit): (usize, &SearchHit)| {
            // A session that is gone by now has no row.
            let title = list::title(self.list.get(&hit.session)?);
            let who = match hit.by {
                Speaker::User => "You",
                Speaker::Model => "The model",
            };
            let (session, seq) = (hit.session.clone(), hit.seq);
            let show = cx.listener(move |this: &mut Self, _, _, _| {
                this.calls.shell.show_message(session.clone(), seq);
            });
            let from = format!("{who} \u{b7} {} \u{b7} {title}", list::ago(hit.at, now()));
            let lines = v_flex()
                .w_full()
                .min_w_0()
                .items_start()
                .text_left()
                .gap(u(1.))
                .child(
                    div()
                        .w_full()
                        .text_size(u(12.))
                        .whitespace_normal()
                        .line_clamp(2)
                        .child(hit.snippet.clone()),
                )
                .child(
                    div()
                        .w_full()
                        .text_size(u(11.))
                        .text_color(c.muted)
                        .truncate()
                        .child(from),
                );
            // It is as high as its two or three lines.
            let label = format!("{who} in {title}: {}", hit.snippet);
            let row = look::row(("hit", at), label, false, lines);
            Some(row.h_auto().py(u(5.)).on_click(show).into_any_element())
        };
        let rows: Vec<AnyElement> = self.hits.iter().enumerate().filter_map(hit).collect();
        if rows.is_empty() {
            return None;
        }
        let text = "In the conversations";
        let head = div()
            .id("found")
            .role(Role::Status)
            .aria_label(text)
            .px(u(8.))
            .pb(u(4.))
            .text_size(u(12.))
            .text_color(c.muted)
            .font_weight(FontWeight::SEMIBOLD)
            .child(text);
        let more = self.more.is_some().then(|| {
            let more = cx.listener(|this: &mut Self, _, _, cx| this.look_for_more(cx));
            let button = button("more-hits", "More messages").ghost();
            button.w_full().on_click(more)
        });
        let all = v_flex()
            .id("hits")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(u(8.))
            .pt(u(10.))
            .gap(u(1.))
            .child(head)
            .children(rows)
            .children(more);
        Some(all.into_any_element())
    }

    /// The heights of the rows of the list.
    fn heights(&self, window: &Window) -> Vec<Size<Pixels>> {
        let rem = window.rem_size();
        let high = |height: f32| size(px(0.), u(height).to_pixels(rem));
        let rows = self.rows.iter().enumerate();
        let mut heights: Vec<_> = rows
            .map(|(at, row)| match row {
                Row::Group { .. } if at == 0 => high(GROUP),
                Row::Group { .. } => high(GAP + GROUP),
                Row::Session { depth: 0, .. } => high(SESSION),
                Row::Session { .. } => high(CHILD),
            })
            .collect();
        if !self.list.archived().is_empty() {
            heights.push(high(GAP + GROUP));
        }
        heights
    }

    /// The way to the archived sessions, after the last row.
    fn archived(&self, cx: &mut Context<Self>) -> AnyElement {
        let count = self.list.archived().len();
        let open = cx.listener(|this: &mut Self, _, _, _| this.calls.shell.reveal(ARCHIVED));
        let label = match count {
            1 => "1 archived session".to_string(),
            n => format!("{n} archived sessions"),
        };
        let content = div()
            .text_size(u(12.))
            .text_color(colors(cx).muted)
            .child(format!("Archived \u{b7} {count}"));
        let row = look::row("archived", label, false, content);
        row.h(u(26.)).on_click(open).into_any_element()
    }

    fn row(&self, at: usize, cx: &mut Context<Self>) -> AnyElement {
        let place = v_flex().size_full().justify_end();
        match self.rows.get(at) {
            Some(row @ Row::Group { .. }) => place.child(self.group(at, row, cx)),
            Some(Row::Session { info, depth, mark }) => {
                let row = self.session(at, info, *depth, *mark, cx);
                place.justify_start().child(row)
            }
            None => place.child(self.archived(cx)),
        }
        .into_any_element()
    }

    fn filters(&self, cx: &mut Context<Self>) -> Div {
        let all = [
            ("All", "Show all", Filter::All),
            ("Needs you", "Show waiting", Filter::NeedsYou),
            ("Running", "Show running", Filter::Running),
        ];
        let buttons = all.into_iter().enumerate();
        let buttons = buttons.map(|(at, (text, label, filter))| {
            let choose = cx.listener(move |this: &mut Self, _, _, cx| {
                this.filter = filter;
                this.refresh(cx);
            });
            let text = match self.list.count(filter) {
                count if count > 0 && filter != Filter::All => format!("{text}  {count}"),
                _ => text.to_string(),
            };
            let is_chosen = self.filter == filter;
            segment(("filter", at), label, is_chosen, cx)
                .px(u(7.))
                .child(div().text_size(u(12.)).child(text))
                .on_click(choose)
        });
        let buttons: Vec<_> = buttons.collect();
        h_flex().flex_wrap().gap(u(2.)).children(buttons)
    }

    /// The button for a new session, the search and the filters.
    fn top(&self, cx: &mut Context<Self>) -> Div {
        let c = colors(cx);
        let prefs = self.calls.shell.prefs().borrow().clone();
        let hint = |command: &str, own: &str| {
            let keys = shortcut(&prefs, command, own)?;
            let hint = div().flex_none().text_size(u(11.)).text_color(c.muted);
            Some(hint.font_weight(FontWeight::NORMAL).child(keys))
        };
        let is_new = *self.workspace.borrow() == "chat" && self.current.is_none();
        let content = h_flex()
            .w_full()
            .min_w_0()
            .gap(u(8.))
            .text_size(u(14.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(icon(IconName::Plus, 15.).text_color(c.accent))
            .child(div().flex_1().min_w_0().truncate().child("New session"))
            .children(hint(NEW.0, NEW.1));
        let new = cx.listener(|this: &mut Self, _, _, _| this.calls.shell.show_session(None));
        let new = look::row("new", "New session", is_new, content)
            .h(u(34.))
            .px(u(10.))
            .on_click(new);
        let is_empty = self.search.read(cx).value().is_empty();
        let search = Input::new(&self.search)
            .small()
            .appearance(false)
            .cleanable(true)
            .aria_label("Search the sessions");
        let search = h_flex()
            .w_full()
            .h(u(32.))
            .px(u(10.))
            .gap(u(8.))
            .rounded(u(6.))
            .bg(c.ground)
            .child(icon(IconName::Search, 14.).text_color(c.muted))
            .child(div().flex_1().min_w_0().mx(u(-8.)).child(search))
            .children(hint(SEARCH.0, SEARCH.1).filter(|_| is_empty));
        v_flex()
            .flex_none()
            .p(u(10.))
            .gap(u(7.))
            .child(new)
            .child(search)
            .child(self.filters(cx))
    }

    /// The machine of the agent, and the way to the settings.
    fn bottom(&self, cx: &mut Context<Self>) -> Div {
        let c = colors(cx);
        let prefs = self.calls.shell.prefs().borrow().clone();
        let keys = shortcut(&prefs, SETTINGS.0, SETTINGS.1);
        let content = h_flex()
            .w_full()
            .gap(u(8.))
            .text_size(u(13.))
            .child(icon(IconName::SlidersHorizontal, 15.))
            .child(div().flex_1().child("Settings"))
            .children(keys.map(|keys| {
                let hint = div().text_size(u(11.)).text_color(c.muted);
                hint.child(keys)
            }));
        let open = cx.listener(|this: &mut Self, _, _, _| this.calls.shell.reveal(SETTINGS.2));
        v_flex()
            .flex_none()
            .p(u(8.))
            .gap(u(2.))
            .border_t_1()
            .border_color(c.line)
            .child(self.machine(cx))
            .child(
                look::row("settings", "Settings", false, content)
                    .h(u(32.))
                    .on_click(open),
            )
    }
}

impl Render for Sessions {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let heights = Rc::new(self.heights(window));
        let whole: Pixels = heights.iter().map(|row| row.height).sum();
        let list = v_virtual_list(cx.entity(), "sessions", heights, |this, range, _, cx| {
            range.map(|at| this.row(at, cx)).collect::<Vec<_>>()
        });
        let list = list.track_scroll(&self.scroll).px(u(8.));
        let found = self.found(cx);
        // With messages under it, the list of the sessions is only as high as its
        // rows, up to a limit: the room below is for the messages.
        let list = match found.is_some() {
            true => {
                let most = u(220.).to_pixels(window.rem_size());
                list.flex_none().h(whole.min(most))
            }
            false => list.flex_1().min_h_0(),
        };
        let has_nothing = self.rows.is_empty() && found.is_none() && self.list.is_live();
        let nothing = has_nothing.then(|| {
            let text = match self.list.sessions().is_empty() {
                true => "No session yet.",
                false => "No session fits.",
            };
            let line = div().id("nothing").role(Role::Status).aria_label(text);
            line.px(u(16.)).pb(u(8.)).text_color(c.muted).child(text)
        });
        v_flex()
            .id("ui-sessions")
            .role(Role::Group)
            .aria_label("Sessions")
            .size_full()
            .text_size(u(13.))
            .child(self.top(cx))
            .children(self.error.clone().map(|error| {
                let line = div()
                    .id("error")
                    .role(Role::Alert)
                    .aria_label(error.clone());
                line.px(u(16.))
                    .pb(u(8.))
                    .text_size(u(12.))
                    .text_color(c.red)
                    .child(error)
            }))
            .children(nothing)
            .child(list)
            .children(found)
            .child(self.bottom(cx))
    }
}

/// The title of the session on the screen. A click gives it another name.
pub struct Title {
    calls: Calls,
    titles: HashMap<SessionId, SessionInfo>,
    current: Option<SessionId>,
    renaming: Option<Renaming>,
    _tasks: [Task<()>; 2],
}

impl Title {
    pub fn new(
        plugin: mh_core::Context,
        agent: Arc<dyn AgentService>,
        shell: Arc<dyn UiShell>,
        items: Items,
        cx: &mut Context<Self>,
    ) -> Self {
        let tasks = [
            read(items, cx, Self::apply, |_, cx| cx.notify()),
            follow_current(&shell, cx, |this, id, cx| {
                this.current = id;
                this.renaming = None;
                cx.notify();
            }),
        ];
        Self {
            calls: Calls {
                plugin,
                agent,
                shell,
            },
            titles: HashMap::new(),
            current: None,
            renaming: None,
            _tasks: tasks,
        }
    }

    fn apply(&mut self, item: Followed<SessionListItem, AgentError>, _: &mut Context<Self>) {
        match item {
            Followed::Item(SessionListItem::Session(session)) => {
                self.titles.insert(session.id.clone(), session);
            }
            Followed::Item(SessionListItem::Removed(session)) => drop(self.titles.remove(&session)),
            _ => {}
        }
    }

    fn renamed(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        if let (Some(renaming), Some(name)) = (self.renaming.take(), name) {
            self.calls.rename(renaming.session, name);
        }
        cx.notify();
    }
}

impl Title {
    /// What the user can do with the session, next to its title.
    fn menu(&self, info: &SessionInfo, cx: &mut Context<Self>) -> AnyElement {
        let (this, info, calls) = (cx.weak_entity(), info.clone(), self.calls.clone());
        let title = list::title(&info);
        let arrow = icon(IconName::ChevronDown, 14.);
        let button = icon_button("title-menu", arrow, format!("More for {title}"));
        button
            .size(u(22.))
            .dropdown_menu(move |menu, _, _| {
                let rename = {
                    let (this, info) = (this.clone(), info.clone());
                    move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                        let _ = this.update(cx, |this, cx| this.rename(&info, window, cx));
                    }
                };
                let (calls, id) = (calls.clone(), info.id.clone());
                let archive = move |_: &gpui::ClickEvent, _: &mut Window, _: &mut App| {
                    calls.archive(id.clone(), true);
                };
                let id = info.id.to_string();
                let copy = move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                    cx.write_to_clipboard(ClipboardItem::new_string(id.clone()));
                };
                let item = |text, name| PopupMenuItem::new(text).icon(name);
                menu.item(item("Rename", IconName::Pencil).on_click(rename))
                    .item(
                        item("Archive", IconName::Archive)
                            .disabled(info.parent.is_some() || info.archived)
                            .on_click(archive),
                    )
                    .separator()
                    .item(item("Copy the id", IconName::Copy).on_click(copy))
            })
            .into_any_element()
    }

    fn rename(&mut self, info: &SessionInfo, window: &mut Window, cx: &mut Context<Self>) {
        self.renaming = Some(Renaming::start(info, window, cx, Self::renamed));
        cx.notify();
    }
}

impl Render for Title {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let info = self.current.as_ref().and_then(|id| self.titles.get(id));
        let line = h_flex().id("title").min_w_0().gap(u(2.)).text_size(u(13.));
        let Some(info) = info.cloned() else {
            let text = div().font_weight(FontWeight::SEMIBOLD).child("New session");
            return line.children(self.current.is_none().then_some(text));
        };
        if let Some(renaming) = self.renaming.as_ref().filter(|r| r.session == info.id) {
            let input = field(&renaming.input, 28.);
            return line
                .w(u(360.))
                // A press in the field must not move the window.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(input.aria_label("Name of the session"));
        }
        let title = list::title(&info);
        let place = h_flex()
            .flex_none()
            .gap(u(6.))
            .text_color(c.muted)
            .child(list::dir_title(&info.project))
            .child(div().text_color(c.faint).child("/"));
        let menu = self.menu(&info, cx);
        let rename = cx.listener(move |this: &mut Self, _, window, cx| {
            this.rename(&info, window, cx);
        });
        let name = Button::new("rename")
            .ghost()
            .flex_shrink_1()
            .min_w_0()
            .h(u(26.))
            .px(u(5.))
            .accessibility_label(format!("Rename {title}"))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(u(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .on_click(rename);
        line.child(place).child(name).child(menu)
    }
}

/// The settings page with the archived sessions.
pub struct Archived {
    calls: Calls,
    list: List,
    deleting: Option<SessionId>,
    _task: Task<()>,
}

impl Archived {
    pub fn new(
        plugin: mh_core::Context,
        agent: Arc<dyn AgentService>,
        shell: Arc<dyn UiShell>,
        items: Items,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            calls: Calls {
                plugin,
                agent,
                shell,
            },
            list: List::default(),
            deleting: None,
            _task: read(items, cx, Self::apply, |_, cx| cx.notify()),
        }
    }

    fn apply(&mut self, item: Followed<SessionListItem, AgentError>, _: &mut Context<Self>) {
        match item {
            Followed::Start => self.list.start(),
            Followed::Failed(_) => {}
            Followed::Item(SessionListItem::Session(session)) => drop(self.list.set(session)),
            Followed::Item(SessionListItem::SnapshotEnd) => self.list.end(),
            Followed::Item(SessionListItem::Removed(session)) => self.list.remove(&session),
        }
    }

    fn row(&self, at: usize, info: &SessionInfo, this: &WeakEntity<Self>, cx: &App) -> AnyElement {
        let title = list::title(info);
        let on = |act: fn(&mut Self, SessionId)| {
            let (this, id) = (this.clone(), info.id.clone());
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |this, cx| {
                    act(this, id.clone());
                    cx.notify();
                });
            }
        };
        let buttons = h_flex().gap(u(8.));
        let buttons = match self.deleting.as_ref() == Some(&info.id) {
            false => {
                let restore = button(("restore", at), "Restore");
                let delete = button(("delete", at), "Delete");
                buttons
                    .child(
                        restore
                            .accessibility_label(format!("Restore {title}"))
                            .on_click(on(|this, id| this.calls.archive(id, false))),
                    )
                    .child(
                        delete
                            .accessibility_label(format!("Delete {title}"))
                            .on_click(on(|this, id| this.deleting = Some(id))),
                    )
            }
            true => {
                let yes = button(("yes", at), "Delete for good").danger();
                let no = button(("no", at), "Keep");
                buttons
                    .child(
                        yes.accessibility_label(format!("Delete {title} for good"))
                            .on_click(on(|this, id| {
                                this.deleting = None;
                                this.calls.delete(id);
                            })),
                    )
                    .child(
                        no.accessibility_label(format!("Keep {title}"))
                            .on_click(on(|this, _| this.deleting = None)),
                    )
            }
        };
        let age = match list::ago(info.active_at, now()).as_str() {
            "now" => "just now".to_string(),
            age => format!("{age} ago"),
        };
        let about = format!("{} \u{b7} {age}", info.cwd.to_string_lossy());
        let label = format!("Archived session {title}");
        let title = div().truncate().child(title);
        let about = div().truncate().child(about);
        settings::row(title, about, buttons, cx)
            .id(("archived", at))
            .role(Role::Group)
            .aria_label(label)
            .into_any_element()
    }
}

impl Render for Archived {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let archived = self.list.archived();
        let rows = archived.iter().enumerate();
        let mut rows: Vec<_> = rows
            .map(|(at, info)| self.row(at, info, &this, cx))
            .collect();
        if rows.is_empty() {
            rows.push(settings::empty_row("No session is archived.", cx));
        }
        settings::page(
            "Archived sessions",
            "An archived session is not in the list, but nothing of it is lost.",
            &self.calls.shell.machine(),
            cx,
        )
        .child(settings::rows(rows, cx))
    }
}
