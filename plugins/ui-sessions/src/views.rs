//! The three views of the plugin.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use contract_agent::{
    AgentError, AgentService, MAX_HITS, SearchCursor, SearchHit, SessionId, SessionInfo,
    SessionListItem, Speaker, Timestamp,
};
use contract_remote::{ConnectionName, Connections};
use contract_ui::{Alert, AlertKind, UiShell};
use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, InteractiveElement as _,
    IntoElement, ListSizingBehavior, ParentElement as _, Render, Role,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, WeakEntity, Window, div,
    prelude::FluentBuilder as _, uniform_list,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_component::{ActiveTheme as _, Selectable as _, Sizable as _, h_flex, v_flex};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use ui_native_api::{Followed, on_runtime};

use crate::list::{self, Filter, List, Mark, Row, Seen};
use crate::{ARCHIVED, SERVERS};

pub type Items = mpsc::Receiver<Followed<SessionListItem, AgentError>>;

/// The key of this plugin in the state of the window.
const STATE: &str = "sessions";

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

/// Makes the rows again when the value changes.
fn on_change<T: Send + Sync + 'static>(
    mut value: watch::Receiver<T>,
    cx: &mut Context<Sessions>,
) -> Task<()> {
    cx.spawn(async move |this, cx| {
        while value.changed().await.is_ok() {
            if this.update(cx, |this, cx| this.refresh(cx)).is_err() {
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
    _tasks: [Task<()>; 5],
    _on_search: Subscription,
}

impl Sessions {
    pub fn new(
        calls: Calls,
        servers: Option<Arc<dyn Connections>>,
        items: Items,
        mut searches: mpsc::UnboundedReceiver<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let shell = calls.shell.clone();
        let placed = shell.place();
        let place = placed.borrow().clone();
        let kept = kept(&shell);
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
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
                this.refresh(cx);
            }),
            focus,
            on_change(shell.place(), cx),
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
        true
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

    /// The server of now. A click lists the others.
    fn server(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let servers = self.servers.clone()?;
        let current = servers.current().borrow().clone();
        let button = Button::new("server")
            .label(format!("Server: {current}"))
            .ghost()
            .small()
            .accessibility_label(format!("Server {current}, switch"));
        let (list, to) = (cx.weak_entity(), self.calls.shell.clone());
        let menu = button.dropdown_menu(move |mut menu, _, _| {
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
        });
        Some(menu.into_any_element())
    }

    fn apply(&mut self, item: Followed<SessionListItem, AgentError>, _: &mut Context<Self>) {
        self.follow_place();
        match item {
            Followed::Start => {
                self.error = None;
                self.list.start();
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

    /// Makes the rows again, and keeps what the next window needs.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.follow_place() {
            self.look(cx);
        }
        if let Some(current) = self.current.clone() {
            self.list.look(&current);
        }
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
            menu.item(PopupMenuItem::new("Rename").on_click(rename))
                .item(
                    PopupMenuItem::new("Archive")
                        .disabled(!is_top)
                        .on_click(archive),
                )
                .item(
                    PopupMenuItem::new("Delete")
                        .disabled(!is_top)
                        .on_click(delete),
                )
                .separator()
                .item(PopupMenuItem::new("Copy the id").on_click(copy))
        }
    }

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
        let toggle = {
            let dir = dir.clone();
            cx.listener(move |this: &mut Self, _, _, cx| {
                if !this.closed.remove(&dir) {
                    this.closed.insert(dir.clone());
                }
                this.refresh(cx);
            })
        };
        let state = if *is_open { "open" } else { "closed" };
        let name = format!("Directory {title}, {count} sessions, {state}");
        let arrow = if *is_open { "\u{25be}" } else { "\u{25b8}" };
        Button::new(("group", at))
            .ghost()
            .xsmall()
            .w_full()
            .justify_start()
            .accessibility_label(name)
            .tooltip(dir.to_string_lossy().into_owned())
            .on_click(toggle)
            .child(
                h_flex()
                    .w_full()
                    .gap_1()
                    .text_color(cx.theme().muted_foreground)
                    .child(arrow)
                    .child(div().flex_1().min_w_0().truncate().child(title.clone()))
                    .when(!*is_open, |line| line.child(count.to_string())),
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
        let title = list::title(info);
        let line = h_flex()
            .w_full()
            .gap_1()
            .pl(gpui::px(12. * (depth as f32 + 1.)));
        if let Some(renaming) = self.renaming.as_ref().filter(|r| r.session == info.id) {
            let input = Input::new(&renaming.input).small();
            return line
                .child(input.aria_label("Name of the session"))
                .into_any_element();
        }
        if self.deleting.as_ref() == Some(&info.id) {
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
            let yes = Button::new(("delete", at))
                .label("Delete")
                .danger()
                .xsmall();
            let yes = yes.accessibility_label(format!("Delete {title} for good"));
            let no = Button::new(("keep", at)).label("Keep").ghost().xsmall();
            return line
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(format!("Delete {title}?")),
                )
                .child(yes.on_click(delete))
                .child(
                    no.accessibility_label(format!("Keep {title}"))
                        .on_click(keep),
                )
                .into_any_element();
        }

        let theme = cx.theme();
        let color = match mark {
            Mark::NeedsYou => theme.warning,
            Mark::Running => theme.primary,
            Mark::Failed => theme.danger,
            Mark::Unread => theme.info,
            Mark::None => theme.transparent,
        };
        let muted = theme.muted_foreground;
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
        let id = info.id.clone();
        let show = cx.listener(move |this: &mut Self, _, _, _| {
            this.calls.shell.show_session(Some(id.clone()));
        });
        let open = Button::new(("session", at))
            .ghost()
            .small()
            .flex_1()
            .min_w_0()
            .justify_start()
            .selected(self.current.as_ref() == Some(&info.id))
            .accessibility_label(name)
            .on_click(show)
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(div().size_2().flex_none().rounded_full().bg(color))
                    .child(div().flex_1().min_w_0().truncate().child(title.clone()))
                    .children(tree.map(|tree| {
                        let label = div().flex_none().max_w_24().truncate();
                        label.text_xs().text_color(muted).child(tree)
                    }))
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(muted)
                            .child(list::ago(info.active_at, now())),
                    ),
            );
        let more = Button::new(("more", at)).label("\u{2026}").ghost().xsmall();
        let more = more.accessibility_label(format!("Actions for {title}"));
        line.id(("row", at))
            .child(open)
            .child(more.dropdown_menu(self.menu(info, cx)))
            .context_menu(self.menu(info, cx))
            .into_any_element()
    }

    /// The messages with the words of the search, under the sessions. `None` when
    /// there is none. A click on one shows it in its session.
    fn found(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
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
                .items_start()
                .text_left()
                .child(
                    div()
                        .w_full()
                        .text_sm()
                        .whitespace_normal()
                        .line_clamp(2)
                        .child(hit.snippet.clone()),
                )
                .child(
                    div()
                        .w_full()
                        .text_xs()
                        .text_color(muted)
                        .truncate()
                        .child(from),
                );
            // A button, so that it has the keys and the look of the other rows. It is
            // as high as its two or three lines.
            let row = Button::new(("hit", at))
                .ghost()
                .w_full()
                .h_auto()
                .py_1()
                .justify_start()
                .accessibility_label(format!("{who} in {title}: {}", hit.snippet))
                .on_click(show)
                .child(lines);
            Some(row.into_any_element())
        };
        let rows: Vec<AnyElement> = self.hits.iter().enumerate().filter_map(hit).collect();
        if rows.is_empty() {
            return None;
        }
        let text = "In the conversations";
        let head = div().id("found").role(Role::Status).aria_label(text);
        let head = head.px_2().text_xs().text_color(muted).child(text);
        let more = self.more.is_some().then(|| {
            let more = cx.listener(|this: &mut Self, _, _, cx| this.look_for_more(cx));
            let button = Button::new("more-hits").label("More messages");
            button.ghost().xsmall().w_full().on_click(more)
        });
        let all = v_flex()
            .id("hits")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_1()
            .child(head)
            .children(rows)
            .children(more);
        Some(all.into_any_element())
    }

    fn row(&self, at: usize, cx: &mut Context<Self>) -> AnyElement {
        let row = match &self.rows[at] {
            row @ Row::Group { .. } => self.group(at, row, cx),
            Row::Session { info, depth, mark } => self.session(at, info, *depth, *mark, cx),
        };
        // The list takes the height of its first row for all rows, and the row of a
        // directory is lower than the one of a session.
        h_flex().w_full().h_6().child(row).into_any_element()
    }

    fn filters(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let all = [
            ("All", Filter::All),
            ("Waiting", Filter::NeedsYou),
            ("Running", Filter::Running),
        ];
        let buttons = all.into_iter().enumerate().map(|(at, (label, filter))| {
            let choose = cx.listener(move |this: &mut Self, _, _, cx| {
                this.filter = filter;
                this.refresh(cx);
            });
            let button = Button::new(("filter", at)).label(label).ghost().xsmall();
            let button = button.accessibility_label(format!("Show {}", label.to_lowercase()));
            button.selected(self.filter == filter).on_click(choose)
        });
        h_flex().gap_1().children(buttons)
    }
}

impl Render for Sessions {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let new = cx.listener(|this: &mut Self, _, _, _| this.calls.shell.show_session(None));
        let rows = cx.processor(|this: &mut Self, range: std::ops::Range<usize>, _, cx| {
            range.map(|at| this.row(at, cx)).collect::<Vec<_>>()
        });
        let list = uniform_list("sessions", self.rows.len(), rows);
        let found = self.found(cx);
        // With messages under it, the list of the sessions is only as high as its
        // rows, up to a limit: the room below is for the messages.
        let list = match found.is_some() {
            true => {
                let list = list.with_sizing_behavior(ListSizingBehavior::Infer);
                list.flex_none().max_h_48()
            }
            false => list.flex_1().min_h_0(),
        };
        let muted = cx.theme().muted_foreground;
        let has_nothing = self.rows.is_empty() && found.is_none() && self.list.is_live();
        let nothing = has_nothing.then(|| {
            let text = match self.list.sessions().is_empty() {
                true => "No session yet.",
                false => "No session fits.",
            };
            let line = div().id("nothing").role(Role::Status).aria_label(text);
            line.px_2().text_sm().text_color(muted).child(text)
        });
        let archived = self.list.archived().len();
        let archived = (archived > 0).then(|| {
            let open = cx.listener(|this: &mut Self, _, _, _| this.calls.shell.reveal(ARCHIVED));
            let label = match archived {
                1 => "1 archived session".to_string(),
                n => format!("{n} archived sessions"),
            };
            Button::new("archived")
                .label(label)
                .ghost()
                .xsmall()
                .on_click(open)
        });
        v_flex()
            .id("ui-sessions")
            .role(Role::Group)
            .aria_label("Sessions")
            .size_full()
            .gap_1()
            .p_2()
            .child(
                Button::new("new")
                    .label("New session")
                    .outline()
                    .small()
                    .selected(self.current.is_none())
                    .on_click(new),
            )
            .child(
                Input::new(&self.search)
                    .small()
                    .aria_label("Search the sessions"),
            )
            .child(self.filters(cx))
            .children(self.error.clone().map(|error| {
                let line = div()
                    .id("error")
                    .role(Role::Alert)
                    .aria_label(error.clone());
                line.text_sm().text_color(cx.theme().danger).child(error)
            }))
            .children(nothing)
            .child(list)
            .children(found)
            .children(archived)
            .children(self.server(cx))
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

impl Render for Title {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let info = self.current.as_ref().and_then(|id| self.titles.get(id));
        let line = h_flex().id("title").max_w(gpui::px(480.)).min_w_0();
        let Some(info) = info.cloned() else {
            return line;
        };
        if let Some(renaming) = self.renaming.as_ref().filter(|r| r.session == info.id) {
            let input = Input::new(&renaming.input).small();
            return line
                .w(gpui::px(320.))
                .child(input.aria_label("Name of the session"));
        }
        let title = list::title(&info);
        let rename = cx.listener(move |this: &mut Self, _, window, cx| {
            this.renaming = Some(Renaming::start(&info, window, cx, Self::renamed));
            cx.notify();
        });
        let button = Button::new("rename").label(title.clone()).ghost().xsmall();
        let button = button.accessibility_label(format!("Rename {title}"));
        line.child(button.on_click(rename))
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
        let muted = cx.theme().muted_foreground;
        let on = |act: fn(&mut Self, SessionId)| {
            let (this, id) = (this.clone(), info.id.clone());
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |this, cx| {
                    act(this, id.clone());
                    cx.notify();
                });
            }
        };
        let is_asked = self.deleting.as_ref() == Some(&info.id);
        let buttons = match is_asked {
            false => {
                let restore = Button::new(("restore", at))
                    .label("Restore")
                    .outline()
                    .xsmall();
                let restore = restore.accessibility_label(format!("Restore {title}"));
                let delete = Button::new(("delete", at)).label("Delete").ghost().xsmall();
                let delete = delete.accessibility_label(format!("Delete {title}"));
                h_flex()
                    .gap_1()
                    .child(restore.on_click(on(|this, id| this.calls.archive(id, false))))
                    .child(delete.on_click(on(|this, id| this.deleting = Some(id))))
            }
            true => {
                let yes = Button::new(("yes", at))
                    .label("Delete for good")
                    .danger()
                    .xsmall();
                let yes = yes.accessibility_label(format!("Delete {title} for good"));
                let no = Button::new(("no", at)).label("Keep").ghost().xsmall();
                let no = no.accessibility_label(format!("Keep {title}"));
                h_flex()
                    .gap_1()
                    .child(yes.on_click(on(|this, id| {
                        this.deleting = None;
                        this.calls.delete(id);
                    })))
                    .child(no.on_click(on(|this, _| this.deleting = None)))
            }
        };
        let about = format!(
            "{}, {} ago",
            info.cwd.to_string_lossy(),
            list::ago(info.active_at, now())
        );
        h_flex()
            .id(("archived", at))
            .role(Role::Group)
            .aria_label(format!("Archived session {title}"))
            .w_full()
            .gap_4()
            .justify_between()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().child(title))
                    .child(div().truncate().text_sm().text_color(muted).child(about)),
            )
            .child(buttons)
            .into_any_element()
    }
}

impl Render for Archived {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let archived = self.list.archived();
        let rows: Vec<AnyElement> = archived
            .iter()
            .enumerate()
            .map(|(at, info)| self.row(at, info, &this, cx))
            .collect();
        let nothing = rows.is_empty().then(|| {
            let text = "No session is archived.";
            let line = div().id("nothing").role(Role::Status).aria_label(text);
            line.text_color(cx.theme().muted_foreground).child(text)
        });
        v_flex()
            .id("archived-sessions")
            .role(Role::Group)
            .aria_label("Archived sessions")
            .w_full()
            .max_w(gpui::px(720.))
            .gap_4()
            .p_6()
            .child(div().text_xl().child("Archived sessions"))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("An archived session is not in the list, but nothing of it is lost."),
            )
            .children(nothing)
            .children(rows)
    }
}
