//! The view: the tree of the working directory, and below it the file that the user
//! chose.

use std::collections::BTreeSet;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use contract_ui::{Insert, UiShell};
use contract_workspace::{
    EntryKind, FileText, SessionId, WORKSPACE_SERVICE, WorkspaceError, WorkspaceService,
};
use futures_util::future::{join, join_all};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Role, StatefulInteractiveElement as _, Styled as _, Task, Window,
    div, prelude::FluentBuilder as _, px, relative, uniform_list,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Editor, EditorState};
use gpui_component::{ActiveTheme as _, Selectable as _, Sizable as _, h_flex, v_flex};
use ui_native_api::{Followed, follow, on_runtime};

use crate::tree::{self, Listed, Row, Tree};

/// The height of a line of the tree, in pixels. The list needs one height for all.
const ROW: f32 = 24.0;
/// How far a level of the tree is to the right of the one above.
const INDENT: f32 = 12.0;

const NO_SESSION: &str =
    "This session does not exist yet. Its files show here after the first message.";

/// What the Service said about a file.
type Read = Result<FileText, WorkspaceError>;

/// What the view shows for the selected file. The text itself is in the editor.
enum Content {
    Text { size: u64, is_cut: bool },
    Binary { size: u64 },
    Failed(String),
}

/// What the next question to the Service asks for.
#[derive(Default)]
struct Wanted {
    /// Everything on the screen: something changed, and nobody knows what.
    is_all: bool,
    dirs: BTreeSet<PathBuf>,
    is_file: bool,
}

/// A size for a person.
fn size(bytes: u64) -> String {
    const STEP: f64 = 1024.0;
    match bytes as f64 {
        _ if bytes == 1 => "1 byte".to_string(),
        size if size < STEP => format!("{bytes} bytes"),
        size if size < STEP * STEP => format!("{:.1} KiB", size / STEP),
        size if size < STEP * STEP * STEP => format!("{:.1} MiB", size / (STEP * STEP)),
        size => format!("{:.1} GiB", size / (STEP * STEP * STEP)),
    }
}

/// The name of the language of a file, for the colors: the end of its name, or the
/// whole name of a file like `Makefile`.
fn language(path: &Path) -> String {
    let name = path.extension().or(path.file_name()).unwrap_or_default();
    name.to_string_lossy().to_lowercase()
}

pub struct Files {
    plugin: mh_core::Context,
    workspace: Arc<dyn WorkspaceService>,
    shell: Arc<dyn UiShell>,
    session: Option<SessionId>,
    tree: Tree,
    rows: Vec<Row>,
    /// `None` while the answer for the selected file is on its way.
    content: Option<Content>,
    editor: Entity<EditorState>,
    /// The file whose text the editor has.
    in_editor: Option<PathBuf>,
    /// `false` after the server said that it does not offer the Service.
    is_exported: bool,
    /// Why no signal comes after a change.
    unfollowed: Option<String>,
    wanted: Wanted,
    /// A question is on its way. The next one waits, so that an old answer never
    /// comes after a new one.
    is_loading: bool,
    _session: Task<()>,
    _signals: Task<()>,
    _load: Task<()>,
}

impl Files {
    pub fn new(
        plugin: mh_core::Context,
        workspace: Arc<dyn WorkspaceService>,
        shell: Arc<dyn UiShell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut session = shell.session();
        let on_session = cx.spawn_in(window, async move |this, cx| {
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
        Self {
            plugin,
            workspace,
            shell,
            session: None,
            tree: Tree::default(),
            rows: Vec::new(),
            content: None,
            editor: cx.new(|cx| EditorState::new(window, cx)),
            in_editor: None,
            is_exported: true,
            unfollowed: None,
            wanted: Wanted::default(),
            is_loading: false,
            _session: on_session,
            _signals: Task::ready(()),
            _load: Task::ready(()),
        }
    }

    /// Another session is on the screen: everything starts again.
    fn show(&mut self, session: Option<SessionId>, window: &mut Window, cx: &mut Context<Self>) {
        // The same one again changes nothing: the tree stays open as it is.
        if self.session == session {
            return;
        }
        self.session = session.clone();
        self.tree = Tree::default();
        self.rows = Vec::new();
        self.content = None;
        self.in_editor = None;
        self.is_exported = true;
        self.unfollowed = None;
        self.wanted = Wanted::default();
        self.is_loading = false;
        // The answers for the last session are of no use.
        self._load = Task::ready(());
        self._signals = Task::ready(());
        cx.notify();
        let Some(session) = session else {
            return;
        };
        let workspace = self.workspace.clone();
        let mut signals = follow(&self.plugin, move || {
            let (workspace, session) = (workspace.clone(), session.clone());
            async move { workspace.watch(session).await }
        });
        self._signals = cx.spawn_in(window, async move |this, cx| {
            while let Some(signal) = signals.recv().await {
                let heard = this.update_in(cx, |this: &mut Self, window, cx| {
                    this.signal(signal, window, cx);
                });
                if heard.is_err() {
                    return;
                }
            }
        });
        // The subscription can take long, so the first question does not wait for it.
        self.wanted.is_all = true;
        self.load(window, cx);
    }

    fn signal(
        &mut self,
        signal: Followed<(), WorkspaceError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match signal {
            // A change before the subscription made no signal.
            Followed::Start => {
                self.is_exported = true;
                self.unfollowed = None;
                self.wanted.is_all = true;
            }
            Followed::Item(()) => self.wanted.is_all = true,
            Followed::Failed(WorkspaceError::NotExported(_)) => self.is_exported = false,
            Followed::Failed(error) => {
                self.unfollowed = Some(error.to_string());
                // The files can be there without the signals. When they are not, this
                // asks again, as often as the subscription is tried.
                if !matches!(self.tree.top(), Some(Ok(_))) {
                    self.wanted.is_all = true;
                }
            }
        }
        self.load(window, cx);
        cx.notify();
    }

    /// Asks the Service for what is wanted, when no other question is on its way.
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        let has_work = self.wanted.is_all || self.wanted.is_file || !self.wanted.dirs.is_empty();
        if self.is_loading || !has_work {
            return;
        }
        let wanted = std::mem::take(&mut self.wanted);
        let dirs = match wanted.is_all {
            true => self.tree.shown(tree::root()),
            false => wanted.dirs.into_iter().collect(),
        };
        let file = self.tree.selected.clone();
        let file = file.filter(|_| wanted.is_all || wanted.is_file);
        self.is_loading = true;
        let workspace = self.workspace.clone();
        let answer = on_runtime(&self.plugin, async move {
            let list = |dir: PathBuf| {
                let (workspace, session) = (workspace.clone(), session.clone());
                async move {
                    let listed = workspace.list(session, dir.clone()).await;
                    (dir, listed)
                }
            };
            let read = async {
                match file {
                    Some(path) => {
                        let read = workspace.read(session.clone(), path.clone()).await;
                        Some((path, read))
                    }
                    None => None,
                }
            };
            join(join_all(dirs.into_iter().map(list)), read).await
        });
        self._load = cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            let _ = this.update_in(cx, |this: &mut Self, window, cx| {
                this.is_loading = false;
                // Without an answer, the plugin was stopped.
                if let Ok((listed, read)) = answer {
                    this.loaded(listed, read, window, cx);
                }
                this.load(window, cx);
            });
        });
    }

    fn loaded(
        &mut self,
        listed: Vec<(PathBuf, Listed)>,
        read: Option<(PathBuf, Read)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (dir, listed) in listed {
            if let Err(WorkspaceError::NotExported(_)) = listed {
                self.is_exported = false;
            }
            self.tree.set(dir, listed);
        }
        self.tree.prune();
        // The user can have chosen another file since the question.
        if let Some((path, read)) = read
            && self.tree.selected.as_ref() == Some(&path)
        {
            self.read(&path, read, window, cx);
        }
        if self.tree.selected.is_none() {
            self.content = None;
        }
        self.rows = self.tree.rows();
        cx.notify();
    }

    fn read(&mut self, path: &Path, read: Read, window: &mut Window, cx: &mut Context<Self>) {
        self.content = Some(match read {
            Ok(FileText::Text { text, size, is_cut }) => {
                let is_other = self.in_editor.as_deref() != Some(path);
                self.in_editor = Some(path.to_path_buf());
                self.editor.update(cx, |editor, cx| {
                    if is_other {
                        editor.set_highlighter(language(path), cx);
                    }
                    // The same text again keeps the place that the user scrolled to.
                    if is_other || editor.value() != text {
                        editor.set_value(text, window, cx);
                    }
                });
                Content::Text { size, is_cut }
            }
            Ok(FileText::Binary { size }) => Content::Binary { size },
            Err(error) => Content::Failed(error.to_string()),
        });
    }

    fn toggle(&mut self, dir: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if self.tree.toggle(dir) {
            // Also what was open below it the last time.
            self.wanted.dirs.extend(self.tree.shown(dir));
            self.load(window, cx);
        }
        self.rows = self.tree.rows();
        cx.notify();
    }

    /// Shows a file. A click on the file that is shown reads it again.
    fn select(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.tree.selected.as_ref() != Some(&path) {
            self.content = None;
            self.tree.selected = Some(path);
        }
        self.wanted.is_file = true;
        self.load(window, cx);
        cx.notify();
    }

    fn row(&self, at: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme();
        let (muted, danger) = (theme.muted_foreground, theme.danger);
        let line = |depth: usize| {
            let line = h_flex().w_full().h(px(ROW));
            line.pl(px(INDENT * depth as f32))
        };
        let (path, name, kind, depth, is_ignored, is_open) = match self.rows.get(at)?.clone() {
            Row::Note {
                text,
                depth,
                is_error,
            } => {
                let (role, color) = match is_error {
                    true => (Role::Alert, danger),
                    false => (Role::Status, muted),
                };
                let note = div().id(("note", at)).role(role).aria_label(text.clone());
                let note = note.px_2().min_w_0().truncate().text_color(color);
                return Some(line(depth).child(note.child(text)).into_any_element());
            }
            Row::Entry {
                path,
                name,
                kind,
                depth,
                is_ignored,
                is_open,
            } => (path, name, kind, depth, is_ignored, is_open),
        };
        let shown = path.to_string_lossy().into_owned();
        let (mut label, mark) = match (kind, is_open) {
            (EntryKind::Dir, true) => (format!("Directory {shown}, open"), "\u{25be}"),
            (EntryKind::Dir, false) => (format!("Directory {shown}, closed"), "\u{25b8}"),
            (EntryKind::File, _) => (format!("File {shown}"), ""),
            (EntryKind::Symlink, _) => (format!("Link {shown}"), "\u{2192}"),
            (EntryKind::Other, _) => (format!("{shown}, not a file"), ""),
        };
        if is_ignored {
            label.push_str(", ignored");
        }
        let text = h_flex()
            .w_full()
            .gap_1()
            .when(is_ignored, |text| text.text_color(muted))
            .child(div().w(px(INDENT)).flex_none().child(mark))
            .child(div().flex_1().min_w_0().truncate().child(name));
        // Something like a socket has no content to show.
        if kind == EntryKind::Other {
            let entry = div().id(("other", at)).role(Role::Label).aria_label(label);
            let entry = entry.w_full().px_2().text_color(muted);
            return Some(line(depth).child(entry.child(text)).into_any_element());
        }
        let is_selected = self.tree.selected.as_ref() == Some(&path);
        let click = cx.listener(move |this: &mut Self, _, window, cx| match kind {
            EntryKind::Dir => this.toggle(&path, window, cx),
            _ => this.select(path.clone(), window, cx),
        });
        let button = Button::new(("entry", at))
            .ghost()
            .xsmall()
            .w_full()
            .justify_start()
            .selected(is_selected)
            .accessibility_label(label)
            .tooltip(shown)
            .on_click(click);
        let button = match kind {
            EntryKind::Dir => button.aria_expanded(is_open),
            _ => button,
        };
        Some(line(depth).child(button.child(text)).into_any_element())
    }

    /// The upper part: the tree, or why there is none.
    fn tree(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, danger) = (theme.muted_foreground, theme.danger);
        let part = v_flex().flex_1().min_h_0().gap_1().p_1();
        let part = match self.tree.top() {
            None => {
                let text = "Loading the files";
                let line = div().id("loading").role(Role::Status).aria_label(text);
                part.child(line.px_2().text_color(muted).child(text))
            }
            Some(Err(error)) => {
                let error = error.to_string();
                let ask = cx.listener(|this: &mut Self, _, window, cx| {
                    this.wanted.is_all = true;
                    this.load(window, cx);
                });
                let again = Button::new("again").label("Try again").outline().small();
                let line = div().id("failed").role(Role::Alert);
                let line = line.aria_label(error.clone()).px_2().text_color(danger);
                part.child(line.child(error))
                    .child(h_flex().px_2().child(again.on_click(ask)))
            }
            Some(Ok(_)) => {
                let rows = cx.processor(|this: &mut Self, range: Range<usize>, _, cx| {
                    range.filter_map(|at| this.row(at, cx)).collect::<Vec<_>>()
                });
                let list = uniform_list("tree", self.rows.len(), rows);
                part.child(list.flex_1().min_h_0())
            }
        };
        let unfollowed = self.unfollowed.as_ref().map(|error| {
            let text = format!("Changes do not show by themselves: {error}");
            let line = div().id("unfollowed").role(Role::Status);
            let line = line.aria_label(text.clone()).px_2().text_color(muted);
            line.child(text)
        });
        part.children(unfollowed).into_any_element()
    }

    /// The lower part: the selected file.
    fn file(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let path = self.tree.selected.clone()?;
        let shown = path.to_string_lossy().into_owned();
        let theme = cx.theme();
        let (border, muted, danger) = (theme.border, theme.muted_foreground, theme.danger);
        let add = cx.listener(move |this: &mut Self, _, _, _| {
            let item = Insert::File(path.clone());
            this.shell.insert(this.session.clone(), item);
        });
        let close = cx.listener(|this: &mut Self, _, _, cx| {
            this.tree.selected = None;
            this.content = None;
            cx.notify();
        });
        let name = div().id("selected").role(Role::Label);
        let name = name.aria_label(format!("Selected file {shown}"));
        let head = h_flex()
            .flex_none()
            .gap_2()
            .px_2()
            .py_1()
            .child(name.flex_1().min_w_0().truncate().child(shown.clone()))
            .child(
                Button::new("add")
                    .label("Add to conversation")
                    .outline()
                    .xsmall()
                    .on_click(add),
            )
            .child(
                Button::new("close")
                    .label("Close")
                    .ghost()
                    .xsmall()
                    .accessibility_label(format!("Close {shown}"))
                    .on_click(close),
            );
        let status = |text: String| {
            let line = div()
                .id("about")
                .role(Role::Status)
                .aria_label(text.clone());
            line.flex_none().px_2().text_color(muted).child(text)
        };
        let part = v_flex()
            .flex_1()
            .min_h_0()
            .border_t_1()
            .border_color(border);
        let part = part.child(head);
        let part = match &self.content {
            None => part,
            Some(Content::Failed(error)) => {
                let line = div().id("unread").role(Role::Alert);
                let line = line.aria_label(error.clone()).px_2().text_color(danger);
                part.child(line.child(error.clone()))
            }
            Some(Content::Binary { size: bytes }) => part.child(status(format!(
                "This is a binary file of {}. It is not shown.",
                size(*bytes)
            ))),
            Some(Content::Text {
                size: bytes,
                is_cut,
            }) => {
                let cut = is_cut.then(|| {
                    let first = size(contract_workspace::MAX_READ as u64);
                    let all = size(*bytes);
                    status(format!("Only the first {first} of {all} are shown."))
                });
                let editor = Editor::new(&self.editor)
                    .readonly(true)
                    .bordered(false)
                    .aria_label(format!("Content of {shown}"))
                    .h(relative(1.));
                part.children(cut)
                    .child(div().flex_1().min_h_0().child(editor))
            }
        };
        Some(part.into_any_element())
    }
}

impl Render for Files {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let panel = v_flex()
            .id("ui-files")
            .role(Role::Group)
            .aria_label("Files of the working directory")
            .size_full()
            .text_sm();
        let explain = |text: String| {
            let line = div().id("explanation").role(Role::Status);
            let line = line.aria_label(text.clone()).p_3();
            line.text_color(cx.theme().muted_foreground).child(text)
        };
        if self.session.is_none() {
            return panel.child(explain(NO_SESSION.to_string()));
        }
        if !self.is_exported {
            return panel.child(explain(format!(
                "The server does not offer its files to clients. The owner of the server can \
                 add `{WORKSPACE_SERVICE}` to `export` of `[plugin.rpc-server]`."
            )));
        }
        let tree = self.tree(cx);
        panel.child(tree).children(self.file(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_for_a_person() {
        assert_eq!(size(0), "0 bytes");
        assert_eq!(size(1), "1 byte");
        assert_eq!(size(1023), "1023 bytes");
        assert_eq!(size(1536), "1.5 KiB");
        assert_eq!(size(1024 * 1024), "1.0 MiB");
        assert_eq!(size(3 * 1024 * 1024 * 1024), "3.0 GiB");
    }

    #[test]
    fn the_language_of_a_file() {
        assert_eq!(language(Path::new("src/Lib.RS")), "rs");
        assert_eq!(language(Path::new("Makefile")), "makefile");
        assert_eq!(language(Path::new("")), "");
    }
}
