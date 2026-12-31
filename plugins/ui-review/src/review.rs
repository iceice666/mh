//! The panel with the changes: the files of a scope, the lines of one file, and what
//! the user does with them: revert them, say something about lines, or commit.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use contract_agent::{AgentError, SessionId, SessionListItem, SessionState};
use contract_ui::{Insert, UiShell};
use contract_workspace::{
    Change, ChangeKind, DiffLine, DiffSummary, FileDiff, Hunk, RepoStatus, Revert, Scope,
    WorkspaceError, WorkspaceService,
};
use gpui::{
    AnyElement, App, AppContext as _, Bounds, Context, Div, ElementId, Entity, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, canvas, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::diff::{
    Diff, DiffAnnotation, DiffFile, DiffHunkSeparator, DiffLinePosition, DiffLineRange, DiffSide,
    DiffState,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::{ActiveTheme as _, Disableable as _, h_flex, v_flex};
use tokio::sync::mpsc;
use ui_native_api::look::{
    self, IconName, button, colors, counts, field, icon, icon_button, segment, segments,
    small_button, tick, u,
};
use ui_native_api::{Badge, Followed, ViewHost, follow, on_runtime};

use crate::VIEW;
use crate::patch::patch;

type Items = mpsc::Receiver<Followed<SessionListItem, AgentError>>;

/// The names of the parts that the panel puts between the lines of a diff. A hunk has
/// its number too.
const HUNK: &str = "hunk";
const COMMENT: &str = "comment-here";

/// What the panel knows about the session.
enum State {
    /// There is no session yet.
    Nothing,
    Loading,
    /// The server does not offer its files.
    NotExported,
    Failed(String),
    Ready(Loaded),
}

struct Loaded {
    /// `None` when the directory is in no repository.
    status: Option<RepoStatus>,
    /// The error says why the scope has nothing to compare.
    changes: Result<Vec<Change>, String>,
}

/// The file whose lines are shown.
struct Open {
    path: PathBuf,
    /// `None` until the answer is there.
    diff: Option<Result<FileDiff, String>>,
    /// The diff element could read it. If not, the lines are shown as plain text.
    is_drawn: bool,
}

/// Lines that the user says something about.
struct Comment {
    path: PathBuf,
    lines: (u32, u32),
    /// They are lines of the file as it was before, which is gone.
    is_old: bool,
}

type Answer = Result<(Option<RepoStatus>, Result<Vec<Change>, WorkspaceError>), WorkspaceError>;

pub struct Review {
    plugin: mh_core::Context,
    files: Arc<dyn WorkspaceService>,
    shell: Arc<dyn UiShell>,
    views: Arc<dyn ViewHost>,
    session: Option<SessionId>,
    scope: Scope,
    state: State,
    open: Option<Open>,
    lines: Entity<DiffState>,
    /// How much of the lines shows. 0 until they were drawn once.
    width: Pixels,
    /// What the user is asked about once more.
    asking: Option<Revert>,
    comment: Option<Comment>,
    words: Entity<InputState>,
    message: Entity<InputState>,
    /// The user is about to commit: there is a field for the message, and each file can
    /// be left out.
    is_committing: bool,
    /// The files that the next commit leaves out.
    left_out: HashSet<PathBuf>,
    /// What the last action did.
    note: Option<String>,
    error: Option<String>,
    is_busy: bool,
    /// The number of the newest question. Answers to older ones are dropped.
    round: u64,
    /// A turn of the session runs.
    in_turn: bool,
    _tasks: [Task<()>; 2],
    _signals: Option<Task<()>>,
    _load: Task<()>,
    _on_words: Subscription,
}

impl Review {
    pub fn new(
        plugin: mh_core::Context,
        files: Arc<dyn WorkspaceService>,
        shell: Arc<dyn UiShell>,
        views: Arc<dyn ViewHost>,
        mut items: Items,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut session = shell.session();
        let follow_session = cx.spawn_in(window, async move |this, cx| {
            loop {
                let id = session.borrow_and_update().clone();
                let shown = this.update_in(cx, |this: &mut Self, window, cx| {
                    this.show(id, window, cx);
                });
                if shown.is_err() || session.changed().await.is_err() {
                    return;
                }
            }
        });
        // What the last turn changed is known when the turn has ended.
        let ends = cx.spawn(async move |this, cx| {
            while let Some(item) = items.recv().await {
                let Followed::Item(SessionListItem::Session(info)) = item else {
                    continue;
                };
                let seen = this.update(cx, |this: &mut Self, cx| {
                    if this.session.as_ref() != Some(&info.id) {
                        return;
                    }
                    let in_turn = info.state != SessionState::Idle;
                    if this.in_turn && !in_turn {
                        this.load(cx);
                    }
                    this.in_turn = in_turn;
                });
                if seen.is_err() {
                    return;
                }
            }
        });
        let words = cx.new(|cx| InputState::new(window, cx).placeholder("What should change?"));
        let on_words = cx.subscribe(&words, |this: &mut Self, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.send_comment(cx);
            }
        });
        Self {
            plugin,
            files,
            shell,
            views,
            session: None,
            scope: Scope::Uncommitted,
            state: State::Nothing,
            open: None,
            lines: cx.new(|cx| DiffState::new([], cx)),
            width: px(0.),
            asking: None,
            comment: None,
            words,
            message: cx.new(|cx| InputState::new(window, cx).placeholder("Commit message")),
            is_committing: false,
            left_out: HashSet::new(),
            note: None,
            error: None,
            is_busy: false,
            round: 0,
            in_turn: false,
            _tasks: [follow_session, ends],
            _signals: None,
            _load: Task::ready(()),
            _on_words: on_words,
        }
    }

    /// Another session is on the screen: everything starts again.
    fn show(&mut self, session: Option<SessionId>, window: &mut Window, cx: &mut Context<Self>) {
        self.session = session.clone();
        self.scope = Scope::Uncommitted;
        (self.open, self.asking, self.comment) = (None, None, None);
        (self.note, self.error, self.in_turn) = (None, None, false);
        self.is_committing = false;
        self.views.set_badge(VIEW, Badge::default());
        self.left_out.clear();
        self.message
            .update(cx, |input, cx| input.set_value("", window, cx));
        let Some(session) = session else {
            self.state = State::Nothing;
            self._signals = None;
            self.round += 1;
            cx.notify();
            return;
        };
        self.state = State::Loading;
        // A signal says that the files changed. The first one comes with the
        // subscription, and it loads the panel.
        let files = self.files.clone();
        let mut signals = follow(&self.plugin, move || {
            let (files, session) = (files.clone(), session.clone());
            async move { files.watch(session).await }
        });
        self._signals = Some(cx.spawn(async move |this, cx| {
            while let Some(signal) = signals.recv().await {
                let heard = this.update(cx, |this: &mut Self, cx| match signal {
                    Followed::Start | Followed::Item(()) => this.load(cx),
                    Followed::Failed(WorkspaceError::NotExported(_)) => {
                        this.state = State::NotExported;
                        cx.notify();
                    }
                    // The answer to the next question says what is wrong.
                    Followed::Failed(_) => this.load(cx),
                });
                if heard.is_err() {
                    return;
                }
            }
        }));
        cx.notify();
    }

    /// Asks for the files of the scope, and for the lines of the open file.
    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        self.round += 1;
        let round = self.round;
        let (files, scope) = (self.files.clone(), self.scope.clone());
        let open = self.open.as_ref().map(|open| open.path.clone());
        let answer = on_runtime(&self.plugin, async move {
            let status = files.status(session.clone()).await?;
            let changes = files.changes(session.clone(), scope.clone()).await;
            let is_there = |path: &PathBuf| match &changes {
                Ok(changes) => changes.iter().any(|change| change.path == *path),
                Err(_) => false,
            };
            let diff = match open.filter(is_there) {
                Some(path) => Some(files.diff(session, scope, path).await),
                None => None,
            };
            Ok((status, changes, diff))
        });
        self._load = cx.spawn(async move |this, cx| {
            let Ok(answer) = answer.await else {
                return;
            };
            let _ = this.update(cx, |this: &mut Self, cx| {
                if this.round == round {
                    let (answer, diff) = match answer {
                        Ok((status, changes, diff)) => (Ok((status, changes)), diff),
                        Err(error) => (Err(error), None),
                    };
                    this.loaded(answer, diff, cx);
                }
            });
        });
    }

    fn loaded(
        &mut self,
        answer: Answer,
        diff: Option<Result<FileDiff, WorkspaceError>>,
        cx: &mut Context<Self>,
    ) {
        let (status, changes) = match answer {
            Ok(answer) => answer,
            Err(WorkspaceError::NotExported(_)) => {
                self.state = State::NotExported;
                return cx.notify();
            }
            Err(error) => {
                self.state = State::Failed(error.to_string());
                return cx.notify();
            }
        };
        // Without a repository only the snapshots of the turns can be compared.
        if status.is_none() && self.scope != Scope::LastTurn {
            self.scope = Scope::LastTurn;
            self.open = None;
            return self.load(cx);
        }
        if let Ok(changes) = &changes {
            let is_there = |path: &PathBuf| changes.iter().any(|change| change.path == *path);
            self.left_out.retain(is_there);
            let lines = |of: fn(&Change) -> u32| changes.iter().map(|c| of(c) as usize).sum();
            let badge = Badge {
                count: changes.len(),
                lines: (!changes.is_empty()).then(|| (lines(|c| c.added), lines(|c| c.removed))),
            };
            self.views.set_badge(VIEW, badge);
        }
        let first = match diff {
            Some(diff) => {
                self.draw(diff.map_err(|error| error.to_string()), &changes, cx);
                None
            }
            // The file has no change any more, or there was none yet: the first one of the
            // list takes its place.
            None => {
                self.open = None;
                let first = changes.as_ref().ok().and_then(|changes| changes.first());
                first.map(|change| change.path.clone())
            }
        };
        let changes = changes.map_err(|error| error.to_string());
        self.state = State::Ready(Loaded { status, changes });
        if let Some(first) = first {
            self.select(&first, cx);
        }
        cx.notify();
    }

    /// Gives the lines of the open file to the diff element.
    fn draw(
        &mut self,
        diff: Result<FileDiff, String>,
        changes: &Result<Vec<Change>, WorkspaceError>,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &mut self.open else {
            return;
        };
        let changes = changes.as_ref().ok();
        let change = changes.and_then(|all| all.iter().find(|change| change.path == open.path));
        let kind = change.map_or(ChangeKind::Modified, |change| change.kind.clone());
        let parsed = match &diff {
            Ok(diff) if !diff.hunks.is_empty() => DiffFile::parse(&patch(diff, &kind)).ok(),
            _ => None,
        };
        open.is_drawn = parsed.is_some();
        self.lines.update(cx, |lines, cx| {
            lines.set_files(parsed.unwrap_or_default(), cx);
        });
        open.diff = Some(diff);
    }

    fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        if scope != self.scope {
            self.scope = scope;
            (self.open, self.asking, self.comment) = (None, None, None);
            (self.note, self.error) = (None, None);
            self.is_committing = false;
            self.load(cx);
            cx.notify();
        }
    }

    /// Shows the lines of a file.
    fn select(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.open.as_ref().is_some_and(|open| open.path == path) {
            return;
        }
        self.comment = None;
        self.open = Some(Open {
            path: path.to_path_buf(),
            diff: None,
            is_drawn: false,
        });
        self.load(cx);
        cx.notify();
    }

    /// Runs a call that changes the files, and loads the panel again after it.
    fn run<F>(&mut self, cx: &mut Context<Self>, call: impl FnOnce(Arc<dyn WorkspaceService>) -> F)
    where
        F: Future<Output = Result<Option<String>, WorkspaceError>> + Send + 'static,
    {
        (self.is_busy, self.error, self.note) = (true, None, None);
        let done = on_runtime(&self.plugin, call(self.files.clone()));
        cx.spawn(async move |this, cx| {
            let Ok(result) = done.await else {
                return;
            };
            let _ = this.update(cx, |this: &mut Self, cx| {
                this.is_busy = false;
                match result {
                    Ok(note) => this.note = note,
                    Err(error) => this.error = Some(error.to_string()),
                }
                this.load(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn revert(&mut self, cx: &mut Context<Self>) {
        let (Some(what), Some(session)) = (self.asking.take(), self.session.clone()) else {
            return;
        };
        self.run(cx, move |files| async move {
            files.revert(session, what).await.map(|()| None)
        });
    }

    fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::Ready(Loaded {
            changes: Ok(changes),
            ..
        }) = &self.state
        else {
            return;
        };
        let Some(session) = self.session.clone() else {
            return;
        };
        let message = self.message.read(cx).value().trim().to_string();
        let is_in = |change: &&Change| !self.left_out.contains(&change.path);
        let mut paths: Vec<PathBuf> = Vec::new();
        for change in changes.iter().filter(is_in) {
            paths.push(change.path.clone());
            // The old name goes away in the same commit.
            if let ChangeKind::Renamed { from } = &change.kind {
                paths.push(from.clone());
            }
        }
        if message.is_empty() || paths.is_empty() {
            self.error = Some("A commit needs a message and one file.".to_string());
            return cx.notify();
        }
        self.message
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.is_committing = false;
        self.run(cx, move |files| async move {
            let commit = files.commit(session, message, paths).await?;
            let short: String = commit.0.chars().take(7).collect();
            Ok(Some(format!("Committed {short}")))
        });
    }

    /// The user wants to say something about these lines.
    fn comment_on(&mut self, range: &DiffLineRange, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.open else {
            return;
        };
        let (first, last) = (range.start() as u32, range.end() as u32);
        self.comment = Some(Comment {
            path: open.path.clone(),
            lines: (first.min(last), first.max(last)),
            is_old: range.side() == DiffSide::Original,
        });
        self.words.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// Gives the comment to the input of the conversation. It goes to the model with
    /// the next message.
    fn send_comment(&mut self, cx: &mut Context<Self>) {
        let text = self.words.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        let Some(comment) = self.comment.take() else {
            return;
        };
        let text = match comment.is_old {
            true => format!("(about the lines that were removed) {text}"),
            false => text,
        };
        let item = Insert::Comment {
            path: comment.path,
            lines: comment.lines,
            text,
        };
        self.shell.insert(self.session.clone(), item);
        self.note = Some("The comment goes with your next message.".to_string());
        cx.notify();
    }

    /// The line at the top: which changes the panel shows, and what the user can do with
    /// all of them.
    fn top(&self, loaded: &Loaded, cx: &mut Context<Self>) -> Div {
        // Without a repository there is no commit and no branch to compare with.
        let has_repo = loaded.status.is_some();
        let all = [
            ("uncommitted", "Uncommitted", Scope::Uncommitted, has_repo),
            ("last-turn", "Last turn", Scope::LastTurn, true),
            ("branch", "Branch", Scope::Branch, has_repo),
        ];
        let mut parts = Vec::new();
        for (id, label, scope, _) in all.into_iter().filter(|scope| scope.3) {
            let to = scope.clone();
            let choose = cx.listener(move |this: &mut Self, _, _, cx| {
                this.set_scope(to.clone(), cx);
            });
            let part = segment(id, label, self.scope == scope, cx);
            let part = part.h(u(22.)).px(u(7.));
            let part = part.child(div().text_size(u(12.)).child(label));
            parts.push(part.on_click(choose));
        }
        let load = cx.listener(|this: &mut Self, _, _, cx| this.load(cx));
        let refresh = icon_button("refresh", icon(IconName::RefreshCw, 12.), "Refresh")
            .size(u(22.))
            .text_color(colors(cx).muted)
            .on_click(load);
        let has_changes = matches!(&loaded.changes, Ok(changes) if !changes.is_empty());
        let what = Revert::All {
            scope: self.scope.clone(),
        };
        let ask = cx.listener(move |this: &mut Self, _, _, cx| {
            this.asking = Some(what.clone());
            cx.notify();
        });
        let revert = has_changes.then(|| {
            let revert = small_button("all-back", "Revert all").ghost();
            revert.disabled(self.is_busy).on_click(ask)
        });
        // Only what is not committed yet can go into a commit.
        let can_commit = has_changes && has_repo && self.scope == Scope::Uncommitted;
        let commit = can_commit.then(|| {
            let toggle = cx.listener(|this: &mut Self, _, window, cx| {
                this.is_committing = !this.is_committing;
                if this.is_committing {
                    this.message.update(cx, |input, cx| input.focus(window, cx));
                }
                cx.notify();
            });
            let arrow = match self.is_committing {
                true => IconName::ChevronUp,
                false => IconName::ChevronDown,
            };
            let content = h_flex()
                .gap(u(4.))
                .text_size(u(12.))
                .font_weight(FontWeight::MEDIUM)
                .child("Commit")
                .child(icon(arrow, 12.));
            Button::new("open-commit")
                .primary()
                .h(u(26.))
                .px(u(10.))
                .accessibility_label("Commit")
                .child(content)
                .on_click(toggle)
        });
        let buttons = h_flex()
            .flex_none()
            .ml_auto()
            .gap(u(6.))
            .child(refresh)
            .children(revert)
            .children(commit);
        // In a narrow panel the buttons are below the scopes.
        h_flex()
            .w_full()
            .flex_none()
            .flex_wrap()
            .px(u(12.))
            .pt(u(12.))
            .pb(u(6.))
            .gap(u(6.))
            .child(segments(cx).children(parts))
            .child(buttons)
    }

    /// The question before something is reverted for good.
    fn question(&self, what: &Revert, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let text = match what {
            Revert::File { path, .. } => format!("Revert all changes of {}?", path.display()),
            Revert::Hunk { path, hunk, .. } => {
                let line = hunk.new_start.max(1);
                format!("Revert the change at line {line} of {}?", path.display())
            }
            Revert::All { .. } => "Revert all changes of this list?".to_string(),
        };
        let revert = cx.listener(|this: &mut Self, _, _, cx| this.revert(cx));
        let keep = cx.listener(|this: &mut Self, _, _, cx| {
            this.asking = None;
            cx.notify();
        });
        let buttons = h_flex()
            .gap(u(8.))
            .child(button("revert", "Revert").danger().on_click(revert))
            .child(button("keep", "Keep").on_click(keep));
        band(cx)
            .id("question")
            .role(Role::Alert)
            .aria_label(text.clone())
            .bg(c.red_ground)
            .child(format!("{text} This cannot be undone."))
            .child(buttons)
            .into_any_element()
    }

    /// One file of the list.
    fn file(&self, at: usize, change: &Change, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let path = change.path.to_string_lossy().into_owned();
        // What happened to it, when it is more than new lines.
        let (kind, tag) = match &change.kind {
            ChangeKind::Added => ("Added".to_string(), Some("new")),
            ChangeKind::Modified => ("Changed".to_string(), None),
            ChangeKind::Deleted => ("Deleted".to_string(), Some("deleted")),
            ChangeKind::Renamed { from } => {
                (format!("Renamed from {}", from.display()), Some("renamed"))
            }
        };
        let numbers = match change.is_binary {
            true => "binary".to_string(),
            false => format!("+{} -{}", change.added, change.removed),
        };
        let is_open = self.open.as_ref().is_some_and(|o| o.path == change.path);
        let of = change.path.clone();
        let select = cx.listener(move |this: &mut Self, _, _, cx| this.select(&of, cx));
        let small = |text: &'static str| {
            let small = div().flex_none().text_size(u(11.)).text_color(c.muted);
            small
                .font_family(cx.theme().font_family.clone())
                .font_weight(FontWeight::NORMAL)
                .child(text)
        };
        let end = match change.is_binary {
            true => small("binary"),
            false => counts(change.added as usize, change.removed as usize, cx),
        };
        let weight = match is_open {
            true => FontWeight::SEMIBOLD,
            false => FontWeight::NORMAL,
        };
        let group = SharedString::from(format!("change-{at}"));
        let content = h_flex()
            .w_full()
            .min_w_0()
            .gap(u(8.))
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(u(12.))
            .font_weight(weight)
            .child(
                // The name of the file is at the end.
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis_start()
                    .child(path.clone()),
            )
            .children(tag.map(small))
            .child(end.group_hover(group.clone(), |style| style.opacity(0.)));
        let label = format!("{kind} {path}, {numbers}");
        let open = look::row(("file", at), label, is_open, content).h(u(30.));
        let open = match is_open {
            true => open.bg(c.picked).text_color(c.accent),
            false => open.text_color(c.soft),
        };

        // Only what is not committed yet can go into a commit.
        let pick = self.is_committing.then(|| {
            let is_in = !self.left_out.contains(&change.path);
            let of = change.path.clone();
            let choose = cx.listener(move |this: &mut Self, _, _, cx| {
                if !this.left_out.remove(&of) {
                    this.left_out.insert(of.clone());
                }
                cx.notify();
            });
            let name = match is_in {
                true => format!("Leave {path} out of the commit"),
                false => format!("Put {path} into the commit"),
            };
            Button::new(("pick", at))
                .ghost()
                .size(u(26.))
                .p_0()
                .tooltip(name)
                .child(tick(is_in, cx))
                .on_click(choose)
        });
        let what = Revert::File {
            scope: self.scope.clone(),
            path: change.path.clone(),
        };
        let ask = cx.listener(move |this: &mut Self, _, _, cx| {
            this.asking = Some(what.clone());
            cx.notify();
        });
        let back = icon_button(
            ("back", at),
            icon(IconName::Undo2, 13.),
            format!("Revert {path}"),
        );
        let back = back.size(u(22.)).disabled(self.is_busy).on_click(ask);
        h_flex()
            .id(("row", at))
            .group(group.clone())
            .relative()
            .w_full()
            .children(pick)
            .child(open.flex_1().on_click(select))
            .child(
                // It takes the place of the numbers while the pointer is here.
                h_flex()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(u(4.))
                    .opacity(0.)
                    .group_hover(group, |style| style.opacity(1.))
                    .child(back),
            )
            .into_any_element()
    }

    /// The head of a part of the lines, with the way to revert it.
    fn hunk_head(&self, at: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let c = colors(cx);
        let open = self.open.as_ref()?;
        let hunk = match &open.diff {
            Some(Ok(diff)) => diff.hunks.get(at)?,
            _ => return None,
        };
        let line = hunk.new_start.max(1);
        let what = Revert::Hunk {
            scope: self.scope.clone(),
            path: open.path.clone(),
            hunk: hunk.clone(),
        };
        let ask = cx.listener(move |this: &mut Self, _, _, cx| {
            this.asking = Some(what.clone());
            cx.notify();
        });
        let place = format!(
            "@@ -{},{} +{},{} @@",
            hunk.old_start, hunk.old_lines, hunk.new_start, hunk.new_lines
        );
        let revert = Button::new(("part", at))
            .ghost()
            .h(u(22.))
            .px(u(6.))
            .mr(u(-6.))
            .accessibility_label(format!("Revert the change at line {line}"))
            .disabled(self.is_busy)
            .child(div().text_size(u(12.)).child("Revert hunk"))
            .on_click(ask);
        let head = h_flex()
            .w_full()
            .h(u(30.))
            .px(u(12.))
            .bg(c.panel)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(u(12.))
                    .text_color(c.muted)
                    .child(place),
            )
            .child(revert);
        Some(head.into_any_element())
    }

    /// What the panel puts between the lines of the open file.
    fn between(&self, id: &ElementId, cx: &mut Context<Self>) -> Option<AnyElement> {
        match id {
            ElementId::NamedInteger(name, at) if name.as_ref() == HUNK => {
                let head = self.hunk_head(*at as usize, cx)?;
                // The element gives each part some room, but a head goes from edge to edge.
                // It must not be as wide as the longest line: its button would be out of
                // view.
                let head = div().m(gpui::rems(-0.75)).child(head);
                Some(match self.width > px(0.) {
                    true => head.w(self.width).into_any_element(),
                    false => head.into_any_element(),
                })
            }
            _ => {
                let comment = self.comment.as_ref()?;
                Some(self.comment_box(comment, cx))
            }
        }
    }

    /// The lines of the open file, and what the user can do with each part.
    fn lines(&self, open: &Open, cx: &mut Context<Self>) -> AnyElement {
        let note = |text: &str| notice(text.to_string(), cx).into_any_element();
        let diff = match &open.diff {
            None => return note("Loading the lines"),
            Some(Err(error)) => return note(error),
            Some(Ok(diff)) => diff,
        };
        match diff.summary {
            Some(DiffSummary::Binary) => {
                return note("A binary file: its lines cannot be shown.");
            }
            Some(DiffSummary::TooLarge) => return note("The change is too large to show here."),
            None => {}
        }
        if !open.is_drawn {
            // The diff element could not read the patch: the lines as they are.
            return plain(&diff.hunks, cx);
        }
        let path = SharedString::from(open.path.to_string_lossy().into_owned());
        let mut parts = Vec::new();
        if let Some(comment) = self.comment.as_ref().filter(|c| c.path == open.path) {
            let side = match comment.is_old {
                true => DiffSide::Original,
                false => DiffSide::Modified,
            };
            let line = DiffLinePosition::new(path.clone(), side, comment.lines.1 as usize);
            parts.push(DiffAnnotation::line(COMMENT, line));
        }
        // The first head is on top, and each other one below the last line before it.
        let mut before: Option<&DiffLine> = None;
        for (at, hunk) in diff.hunks.iter().enumerate() {
            let id = (HUNK, at);
            let place = before.and_then(|line| match (line.new, line.old) {
                (Some(new), _) => Some((DiffSide::Modified, new)),
                (None, Some(old)) => Some((DiffSide::Original, old)),
                (None, None) => None,
            });
            parts.push(match place {
                None => DiffAnnotation::file(id, path.clone()),
                Some((side, line)) => {
                    let line = DiffLinePosition::new(path.clone(), side, line as usize);
                    DiffAnnotation::line(id, line)
                }
            });
            before = hunk.lines.last().or(before);
        }
        let (review, of_part) = (cx.weak_entity(), cx.weak_entity());
        let lines = Diff::new(&self.lines)
            .header_visible(false)
            .hunk_separator(DiffHunkSeparator::None)
            .annotations(parts)
            .render_annotation(move |part, _, cx| {
                let drawn = of_part.update(cx, |this, cx| this.between(part.id(), cx));
                div().children(drawn.ok().flatten())
            })
            .on_add_annotation(move |range, window, cx| {
                let _ = review.update(cx, |this, cx| this.comment_on(range, window, cx));
            })
            .text_size(u(12.))
            .border(px(0.));
        lines.into_any_element()
    }

    fn comment_box(&self, comment: &Comment, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let (first, last) = comment.lines;
        let lines = match first == last {
            true => format!("line {first}"),
            false => format!("lines {first} to {last}"),
        };
        let about = format!("Comment on {} of {}", lines, comment.path.display());
        let send = cx.listener(|this: &mut Self, _, _, cx| this.send_comment(cx));
        let drop = cx.listener(|this: &mut Self, _, _, cx| {
            this.comment = None;
            cx.notify();
        });
        let quiet = |id: &'static str, text: &'static str, weight: FontWeight| {
            Button::new(id)
                .ghost()
                .h(u(22.))
                .px(u(6.))
                .accessibility_label(text)
                .child(div().text_size(u(12.)).font_weight(weight).child(text))
        };
        v_flex()
            .id("comment")
            .role(Role::Group)
            .aria_label(about)
            .ml(u(32.))
            .px(u(10.))
            .py(u(8.))
            .gap(u(6.))
            .rounded(u(8.))
            .border_1()
            .border_color(c.edge)
            .bg(c.ground)
            .font_family(cx.theme().font_family.clone())
            .text_size(u(13.))
            .child(field(&self.words, 28.).aria_label("Comment"))
            .child(
                h_flex()
                    .w_full()
                    .gap(u(2.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(u(12.))
                            .text_color(c.muted)
                            .child("Goes to the agent with your next message"),
                    )
                    .child(quiet("no-comment", "Cancel", FontWeight::NORMAL).on_click(drop))
                    .child(quiet("comment-add", "Add", FontWeight::SEMIBOLD).on_click(send)),
            )
            .into_any_element()
    }

    /// The message of the next commit.
    fn commit_box(&self, changes: &[Change], cx: &mut Context<Self>) -> AnyElement {
        let is_in = |change: &&Change| !self.left_out.contains(&change.path);
        let count = changes.iter().filter(is_in).count();
        let label = match count {
            1 => "Commit 1 file".to_string(),
            n => format!("Commit {n} files"),
        };
        let commit = cx.listener(|this: &mut Self, _, window, cx| this.commit(window, cx));
        let is_off = self.is_busy || count == 0;
        let commit = button("commit", label)
            .primary()
            .disabled(is_off)
            .on_click(commit);
        let message = field(&self.message, 28.).aria_label("Commit message");
        band(cx)
            .child(
                h_flex()
                    .w_full()
                    .gap(u(8.))
                    .child(div().flex_1().min_w_0().child(message))
                    .child(commit),
            )
            .into_any_element()
    }

    fn ready(&self, loaded: &Loaded, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut all = vec![self.top(loaded, cx).into_any_element()];
        all.extend(self.asking.as_ref().map(|what| self.question(what, cx)));
        if loaded.status.is_none() {
            let text = "This directory is in no git repository. The changes of the last turn \
                        come from the snapshots that mh takes.";
            all.push(notice(text.to_string(), cx).into_any_element());
        }
        let changes = match &loaded.changes {
            Ok(changes) => changes,
            Err(why) => {
                all.push(notice(why.clone(), cx).into_any_element());
                return all;
            }
        };
        if changes.is_empty() {
            all.push(notice("No changes.".to_string(), cx).into_any_element());
            return all;
        }
        if self.is_committing {
            all.push(self.commit_box(changes, cx));
        }
        let rows = changes.iter().enumerate();
        let rows: Vec<_> = rows.map(|(at, change)| self.file(at, change, cx)).collect();
        let list = v_flex()
            .id("changes")
            .w_full()
            .flex_none()
            .max_h(u(220.))
            .overflow_y_scroll()
            .p(u(6.))
            .border_b_1()
            .border_color(colors(cx).line)
            .children(rows);
        all.push(list.into_any_element());
        if let Some(open) = &self.open {
            let this = cx.weak_entity();
            let measure = move |bounds: Bounds<Pixels>, _: &mut Window, cx: &mut App| {
                let width = bounds.size.width;
                let is_new = this.update(cx, |this, _| {
                    let is_new = this.width != width;
                    this.width = width;
                    is_new
                });
                if is_new.unwrap_or(false) {
                    // This frame is on its way already.
                    let this = this.clone();
                    cx.defer(move |cx| drop(this.update(cx, |_, cx| cx.notify())));
                }
            };
            // The first head has a border of its own, over the one of the list.
            let lines = div().relative().flex_1().min_h_0().w_full().mt(px(-1.));
            let lines = lines
                .child(canvas(measure, |_, _, _, _| ()).absolute().size_full())
                .child(self.lines(open, cx));
            all.push(lines.into_any_element());
        }
        all
    }
}

/// A part of the panel over its whole width.
fn band(cx: &App) -> Div {
    v_flex()
        .w_full()
        .flex_none()
        .px(u(12.))
        .py(u(10.))
        .gap(u(8.))
        .border_b_1()
        .border_color(colors(cx).line)
}

/// A line that only says something. A screen reader gets it too.
fn notice(text: String, cx: &App) -> gpui::Stateful<Div> {
    look::notice(text.clone(), cx)
        .id(SharedString::from(text.clone()))
        .role(Role::Status)
        .aria_label(text)
}

/// The lines of the hunks as text, with their signs.
fn plain(hunks: &[Hunk], cx: &Context<Review>) -> AnyElement {
    use contract_workspace::LineKind;
    let c = colors(cx);
    let lines = hunks.iter().flat_map(|hunk| &hunk.lines).map(|line| {
        let row = div().w_full().px(u(12.)).line_height(u(20.));
        let (sign, row) = match line.kind {
            LineKind::Context => (" ", row),
            LineKind::Added => ("+", row.bg(c.added)),
            LineKind::Removed => ("\u{2212}", row.bg(c.removed)),
        };
        row.child(SharedString::from(format!("{sign} {}", line.text)))
    });
    v_flex()
        .id("plain-lines")
        .size_full()
        .overflow_y_scroll()
        .font_family(cx.theme().mono_font_family.clone())
        .text_size(u(12.))
        .children(lines)
        .into_any_element()
}

impl Render for Review {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let about = |text: &'static str| notice(text.to_string(), cx).into_any_element();
        let mut body = Vec::new();
        match &self.state {
            State::Nothing => {
                body.push(about("The changes show here when the session has started."))
            }
            State::Loading => body.push(about("Loading the changes")),
            State::NotExported => body.push(about(
                "This server does not give its files to its clients. Its owner can add \
                 `workspace.service` to `export` of `[plugin.rpc-server]`.",
            )),
            State::Failed(error) => {
                let load = cx.listener(|this: &mut Self, _, _, cx| this.load(cx));
                let again = button("again", "Try again").on_click(load);
                let failed = band(cx)
                    .id("failed")
                    .role(Role::Alert)
                    .aria_label(error.clone())
                    .child(div().text_color(c.red).child(error.clone()))
                    .child(h_flex().child(again));
                body.push(failed.into_any_element());
            }
            State::Ready(loaded) => body = self.ready(loaded, cx),
        }
        let error = self.error.clone().map(|error| {
            let line = band(cx)
                .id("error")
                .role(Role::Alert)
                .aria_label(error.clone());
            line.border_t_1().text_color(c.red).child(error)
        });
        let note = self.note.clone().map(|note| {
            let line = band(cx)
                .id("note")
                .role(Role::Status)
                .aria_label(note.clone());
            line.border_t_1().text_color(c.second).child(note)
        });
        v_flex()
            .id("review")
            .role(Role::Group)
            .aria_label("Review")
            .size_full()
            .text_size(u(13.))
            .children(body)
            .children(error)
            .children(note)
    }
}
