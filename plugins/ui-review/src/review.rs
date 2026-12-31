//! The panel with the changes: the files of a scope, the lines of one file, and what
//! the user does with them: take them back, say something about lines, or commit.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use contract_agent::{AgentError, SessionId, SessionListItem, SessionState};
use contract_ui::{Insert, UiShell};
use contract_workspace::{
    Change, ChangeKind, DiffSummary, FileDiff, Hunk, RepoStatus, Revert, Scope, WorkspaceError,
    WorkspaceService,
};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::diff::{Diff, DiffFile, DiffLineRange, DiffSide, DiffState};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, h_flex, v_flex,
};
use tokio::sync::mpsc;
use ui_native_api::{Followed, follow, on_runtime};

use crate::patch::patch;

type Items = mpsc::Receiver<Followed<SessionListItem, AgentError>>;

/// The height of a line of a diff, and of the longest diff that is shown as a whole.
const ROW: f32 = 22.;
const TALLEST: f32 = 360.;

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

/// The lines of the file that is open.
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
    session: Option<SessionId>,
    scope: Scope,
    state: State,
    open: Option<Open>,
    lines: Entity<DiffState>,
    /// What the user is asked about once more.
    asking: Option<Revert>,
    comment: Option<Comment>,
    words: Entity<InputState>,
    message: Entity<InputState>,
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
            session: None,
            scope: Scope::Uncommitted,
            state: State::Nothing,
            open: None,
            lines: cx.new(|cx| DiffState::new([], cx)),
            asking: None,
            comment: None,
            words,
            message: cx.new(|cx| InputState::new(window, cx).placeholder("Commit message")),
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
        }
        match diff {
            Some(diff) => self.draw(diff.map_err(|error| error.to_string()), &changes, cx),
            // The file has no change any more.
            None => self.open = None,
        }
        let changes = changes.map_err(|error| error.to_string());
        self.state = State::Ready(Loaded { status, changes });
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
            self.load(cx);
            cx.notify();
        }
    }

    /// Opens the lines of a file, or closes them.
    fn toggle(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.comment = None;
        if self.open.as_ref().is_some_and(|open| open.path == path) {
            self.open = None;
            return cx.notify();
        }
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

    fn scopes(&self, loaded: Option<&Loaded>, cx: &mut Context<Self>) -> AnyElement {
        // Without a repository there is no commit and no branch to compare with.
        let has_repo = loaded.is_none_or(|loaded| loaded.status.is_some());
        let all = [
            ("uncommitted", "Uncommitted", Scope::Uncommitted, has_repo),
            ("last-turn", "Last turn", Scope::LastTurn, true),
            ("branch", "Branch", Scope::Branch, has_repo),
        ];
        let mut buttons = Vec::new();
        for (id, label, scope, _) in all.into_iter().filter(|scope| scope.3) {
            let to = scope.clone();
            let choose = cx.listener(move |this: &mut Self, _, _, cx| {
                this.set_scope(to.clone(), cx);
            });
            let button = Button::new(id).label(label).ghost().xsmall();
            buttons.push(button.selected(self.scope == scope).on_click(choose));
        }
        let load = cx.listener(|this: &mut Self, _, _, cx| this.load(cx));
        let refresh = Button::new("refresh").label("Refresh").ghost().xsmall();
        h_flex()
            .gap_1()
            .children(buttons)
            .child(div().flex_1())
            .child(refresh.on_click(load))
            .into_any_element()
    }

    /// The question before something is taken back for good.
    fn question(&self, what: &Revert, cx: &mut Context<Self>) -> AnyElement {
        let text = match what {
            Revert::File { path, .. } => format!("Take back all changes of {}?", path.display()),
            Revert::Hunk { path, hunk, .. } => {
                let line = hunk.new_start.max(1);
                format!("Take back the change at line {line} of {}?", path.display())
            }
            Revert::All { .. } => "Take back all changes of this list?".to_string(),
        };
        let revert = cx.listener(|this: &mut Self, _, _, cx| this.revert(cx));
        let keep = cx.listener(|this: &mut Self, _, _, cx| {
            this.asking = None;
            cx.notify();
        });
        let about = div()
            .text_sm()
            .child(format!("{text} This cannot be undone."));
        let yes = Button::new("take-back")
            .label("Take back")
            .danger()
            .xsmall();
        let no = Button::new("keep").label("Keep").ghost().xsmall();
        v_flex()
            .id("question")
            .role(Role::Alert)
            .aria_label(text)
            .gap_1()
            .p_2()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().danger)
            .child(about)
            .child(
                h_flex()
                    .gap_1()
                    .child(yes.on_click(revert))
                    .child(no.on_click(keep)),
            )
            .into_any_element()
    }

    /// One file of the list.
    fn file(&self, at: usize, change: &Change, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (added, removed, muted) = (theme.success, theme.danger, theme.muted_foreground);
        let path = change.path.to_string_lossy().into_owned();
        let (letter, kind) = match &change.kind {
            ChangeKind::Added => ("A", "Added".to_string()),
            ChangeKind::Modified => ("M", "Changed".to_string()),
            ChangeKind::Deleted => ("D", "Deleted".to_string()),
            ChangeKind::Renamed { from } => ("R", format!("Renamed from {}", from.display())),
        };
        let counts = match change.is_binary {
            true => "binary".to_string(),
            false => format!("+{} -{}", change.added, change.removed),
        };
        let is_open = self.open.as_ref().is_some_and(|o| o.path == change.path);
        let of = change.path.clone();
        let toggle = cx.listener(move |this: &mut Self, _, _, cx| this.toggle(&of, cx));
        let open = Button::new(("file", at))
            .ghost()
            .small()
            .flex_1()
            .min_w_0()
            .justify_start()
            .selected(is_open)
            .accessibility_label(format!("{kind} {path}, {counts}"))
            .on_click(toggle)
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(div().flex_none().text_color(muted).child(letter))
                    .child(div().flex_1().min_w_0().truncate().child(path.clone()))
                    .children((!change.is_binary).then(|| {
                        h_flex()
                            .flex_none()
                            .gap_1()
                            .text_xs()
                            .child(div().text_color(added).child(format!("+{}", change.added)))
                            .child(
                                div()
                                    .text_color(removed)
                                    .child(format!("-{}", change.removed)),
                            )
                    })),
            );
        let mut line = h_flex().id(("row", at)).w_full().gap_1();
        // Only what is not committed yet can go into a commit.
        if self.scope == Scope::Uncommitted {
            let is_in = !self.left_out.contains(&change.path);
            let of = change.path.clone();
            let choose = cx.listener(move |this: &mut Self, _, _, cx| {
                if !this.left_out.remove(&of) {
                    this.left_out.insert(of.clone());
                }
                cx.notify();
            });
            let (mark, name) = match is_in {
                true => ("\u{2713}", format!("Leave {path} out of the commit")),
                false => ("\u{2013}", format!("Put {path} into the commit")),
            };
            let pick = Button::new(("pick", at)).label(mark).ghost().xsmall();
            line = line.child(pick.accessibility_label(name).on_click(choose));
        }
        let what = Revert::File {
            scope: self.scope.clone(),
            path: change.path.clone(),
        };
        let ask = cx.listener(move |this: &mut Self, _, _, cx| {
            this.asking = Some(what.clone());
            cx.notify();
        });
        let back = Button::new(("back", at))
            .label("Take back")
            .ghost()
            .xsmall();
        let back = back.accessibility_label(format!("Take back {path}"));
        line.child(open)
            .child(back.disabled(self.is_busy).on_click(ask))
            .into_any_element()
    }

    /// The lines of the open file, and what the user can do with each part.
    fn lines(&self, open: &Open, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let note = |text: String| said(text, cx).p_2();
        let diff = match &open.diff {
            None => return note("Loading the lines".to_string()).into_any_element(),
            Some(Err(error)) => return note(error.clone()).into_any_element(),
            Some(Ok(diff)) => diff,
        };
        match diff.summary {
            Some(DiffSummary::Binary) => {
                let text = "A binary file: its lines cannot be shown.";
                return note(text.to_string()).into_any_element();
            }
            Some(DiffSummary::TooLarge) => {
                let text = "The change is too large to show here.";
                return note(text.to_string()).into_any_element();
            }
            None => {}
        }
        let mut parts = Vec::new();
        for (at, hunk) in diff.hunks.iter().enumerate() {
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
            let back = Button::new(("part", at))
                .label(format!("Line {line}"))
                .ghost()
                .xsmall();
            let back = back.accessibility_label(format!("Take back the change at line {line}"));
            parts.push(back.disabled(self.is_busy).on_click(ask));
        }
        let body = match open.is_drawn {
            true => {
                let review = cx.weak_entity();
                let lines = Diff::new(&self.lines)
                    .header_visible(false)
                    .on_add_annotation(move |range, window, cx| {
                        let _ = review.update(cx, |this, cx| this.comment_on(range, window, cx));
                    });
                // The element scrolls by itself, so it needs a height. A short change
                // does not take the room of a long one.
                let rows: usize = diff.hunks.iter().map(|hunk| hunk.lines.len() + 1).sum();
                let height = (rows as f32 * ROW + ROW).min(TALLEST);
                div().h(px(height)).w_full().child(lines).into_any_element()
            }
            // The diff element could not read the patch: the lines as they are.
            false => plain(&diff.hunks, cx),
        };
        v_flex()
            .w_full()
            .gap_1()
            .child(body)
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .child(div().text_xs().text_color(muted).child("Take back a part:"))
                    .children(parts),
            )
            .into_any_element()
    }

    fn comment_box(&self, comment: &Comment, cx: &mut Context<Self>) -> AnyElement {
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
        let add = Button::new("comment").label("Add to the message");
        let cancel = Button::new("no-comment").label("Cancel").ghost().xsmall();
        v_flex()
            .id("comment")
            .role(Role::Group)
            .aria_label(about.clone())
            .gap_1()
            .child(div().text_sm().child(about))
            .child(Input::new(&self.words).small().aria_label("Comment"))
            .child(
                h_flex()
                    .gap_1()
                    .child(add.primary().xsmall().on_click(send))
                    .child(cancel.on_click(drop)),
            )
            .into_any_element()
    }

    fn commit_box(&self, changes: &[Change], cx: &mut Context<Self>) -> AnyElement {
        let is_in = |change: &&Change| !self.left_out.contains(&change.path);
        let count = changes.iter().filter(is_in).count();
        let label = match count {
            1 => "Commit 1 file".to_string(),
            n => format!("Commit {n} files"),
        };
        let commit = cx.listener(|this: &mut Self, _, window, cx| this.commit(window, cx));
        let button = Button::new("commit").label(label).primary().small();
        let is_off = self.is_busy || count == 0;
        v_flex()
            .gap_1()
            .child(
                Input::new(&self.message)
                    .small()
                    .aria_label("Commit message"),
            )
            .child(h_flex().child(button.disabled(is_off).on_click(commit)))
            .into_any_element()
    }

    fn ready(&self, loaded: &Loaded, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let note = |text: String| said(text, cx).into_any_element();
        let mut all = Vec::new();
        if loaded.status.is_none() {
            let text = "This directory is in no git repository. The changes of the last turn \
                        come from the snapshots that mh takes.";
            all.push(note(text.to_string()));
        }
        let changes = match &loaded.changes {
            Ok(changes) => changes,
            Err(why) => {
                all.push(note(why.clone()));
                return all;
            }
        };
        if changes.is_empty() {
            all.push(note("No changes.".to_string()));
            return all;
        }
        for (at, change) in changes.iter().enumerate() {
            all.push(self.file(at, change, cx));
            let open = self.open.as_ref().filter(|open| open.path == change.path);
            if let Some(open) = open {
                all.push(self.lines(open, cx));
                let comment = self.comment.as_ref();
                all.extend(comment.map(|comment| self.comment_box(comment, cx)));
            }
        }
        let what = Revert::All {
            scope: self.scope.clone(),
        };
        let ask = cx.listener(move |this: &mut Self, _, _, cx| {
            this.asking = Some(what.clone());
            cx.notify();
        });
        let all_back = Button::new("all-back").label("Take back all");
        let all_back = all_back.ghost().xsmall().disabled(self.is_busy);
        all.push(h_flex().child(all_back.on_click(ask)).into_any_element());
        if self.scope == Scope::Uncommitted && loaded.status.is_some() {
            all.push(self.commit_box(changes, cx));
        }
        all
    }
}

/// A line that only says something. A screen reader gets it too.
fn said(text: String, cx: &Context<Review>) -> gpui::Stateful<gpui::Div> {
    let line = div()
        .id(SharedString::from(text.clone()))
        .role(Role::Status)
        .aria_label(text.clone());
    line.text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text)
}

/// The lines of the hunks as text, with their signs.
fn plain(hunks: &[Hunk], cx: &Context<Review>) -> AnyElement {
    use contract_workspace::LineKind;
    let theme = cx.theme();
    let (added, removed, muted) = (theme.success, theme.danger, theme.muted_foreground);
    let lines = hunks.iter().flat_map(|hunk| &hunk.lines).map(|line| {
        let (sign, color) = match line.kind {
            LineKind::Context => (" ", muted),
            LineKind::Added => ("+", added),
            LineKind::Removed => ("-", removed),
        };
        let text = SharedString::from(format!("{sign} {}", line.text));
        div().text_color(color).child(text)
    });
    v_flex()
        .id("plain-lines")
        .max_h(px(TALLEST))
        .overflow_y_scroll()
        .font_family(theme.mono_font_family.clone())
        .text_xs()
        .children(lines)
        .into_any_element()
}

impl Render for Review {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let about = |text: &'static str| said(text.to_string(), cx).into_any_element();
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
                let line = div()
                    .id("failed")
                    .role(Role::Alert)
                    .aria_label(error.clone());
                let line = line.text_sm().text_color(cx.theme().danger);
                body.push(line.child(error.clone()).into_any_element());
                let load = cx.listener(|this: &mut Self, _, _, cx| this.load(cx));
                let again = Button::new("again").label("Try again").outline().small();
                body.push(h_flex().child(again.on_click(load)).into_any_element());
            }
            State::Ready(loaded) => {
                body.push(self.scopes(Some(loaded), cx));
                body.extend(self.asking.as_ref().map(|what| self.question(what, cx)));
                body.extend(self.ready(loaded, cx));
            }
        }
        let error = self.error.clone().map(|error| {
            let line = div()
                .id("error")
                .role(Role::Alert)
                .aria_label(error.clone());
            line.text_sm().text_color(cx.theme().danger).child(error)
        });
        let note = self.note.clone().map(|note| {
            let line = div().id("note").role(Role::Status).aria_label(note.clone());
            line.text_sm().text_color(muted).child(note)
        });
        v_flex()
            .id("review")
            .role(Role::Group)
            .aria_label("Review")
            .size_full()
            .gap_2()
            .p_2()
            .overflow_y_scroll()
            .children(body)
            .children(error)
            .children(note)
    }
}
