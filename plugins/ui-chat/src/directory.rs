//! The choice of the directory for a new session. The files can be on another machine,
//! so the agent lists them.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use contract_agent::{AgentError, AgentService, Listing, MAX_PAGE};
use gpui::{
    AnyElement, AppContext as _, Context, Div, Entity, EventEmitter, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    uniform_list,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use mh_core::Context as Plugin;
use ui_native_api::look::{self, IconName, button, colors, icon, short_path, u};
use ui_native_api::on_runtime;

use crate::transcript::readable;

/// How many directories of earlier sessions the panel offers.
const RECENT: usize = 10;
/// How many of them, and of the names on the left, are in view.
const ROWS: usize = 6;
const HOME: &str = "~";

/// The user is done with the directory and wants to write the message.
pub struct Done;

/// The directory of a new session: a button with its name, and a panel to choose
/// another one.
pub struct Directory {
    plugin: Plugin,
    agent: Arc<dyn AgentService>,
    input: Entity<InputState>,
    /// The home directory on the machine of the agent, for short paths.
    home: Option<PathBuf>,
    /// The directories of the last sessions, and how many sessions each has.
    recent: Vec<(String, usize)>,
    /// Where a session works that names no directory. A daemon has none.
    default: Option<PathBuf>,
    is_open: bool,
    shown: Result<Shown, String>,
    _start: Task<()>,
    _look: Task<()>,
    _input: Subscription,
}

/// The part of a listing that fits to the text of the input.
#[derive(Debug, Default, PartialEq)]
struct Shown {
    path: PathBuf,
    parent: Option<PathBuf>,
    names: Vec<String>,
    is_cut: bool,
}

impl Shown {
    /// `begin` is the start of a name that is not complete yet.
    fn new(listing: Listing, begin: &str) -> Self {
        let begin = begin.to_lowercase();
        let mut names = listing.names;
        names.retain(|name| {
            let is_wanted = !name.starts_with('.') || begin.starts_with('.');
            is_wanted && name.to_lowercase().starts_with(&begin)
        });
        Self {
            path: listing.path,
            parent: listing.parent,
            names,
            is_cut: listing.is_cut,
        }
    }
}

/// The directory `text`, or the names in its parent that begin like it.
async fn look(agent: &dyn AgentService, text: String) -> Result<Shown, String> {
    let list = |path: &str| agent.list_directories(Some(path.into()));
    let error = match list(&text).await {
        Ok(listing) => return Ok(Shown::new(listing, "")),
        Err(error) => error,
    };
    if let AgentError::InvalidCwd(_) = error
        && let Some((parent, begin)) = text.rsplit_once('/')
        && let Ok(listing) = list(&format!("{parent}/")).await
    {
        return Ok(Shown::new(listing, begin));
    }
    Err(error.to_string())
}

impl EventEmitter<Done> for Directory {}

impl Directory {
    pub fn new(
        plugin: Plugin,
        agent: Arc<dyn AgentService>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("~/code/project"));
        let on_input = cx.subscribe(&input, |this, _, event, cx| match event {
            InputEvent::PressEnter { .. } => {
                this.close(cx);
                cx.emit(Done);
            }
            InputEvent::Change if this.is_open => this.look(cx),
            _ => {}
        });
        Self {
            plugin,
            agent,
            input,
            home: None,
            recent: Vec::new(),
            default: None,
            is_open: false,
            shown: Ok(Shown::default()),
            _start: Task::ready(()),
            _look: Task::ready(()),
            _input: on_input,
        }
    }

    /// What the user has chosen. `None` is the default of the agent.
    pub fn value(&self, cx: &Context<impl Render>) -> Option<PathBuf> {
        let text = self.input.read(cx).value().trim().to_string();
        (!text.is_empty()).then(|| PathBuf::from(text))
    }

    /// A new session is on the screen.
    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close(cx);
        let agent = self.agent.clone();
        let asked = on_runtime(&self.plugin, async move {
            let page = agent.list_sessions(None, MAX_PAGE).await;
            (page, agent.list_directories(None).await)
        });
        self._start = cx.spawn_in(window, async move |this, cx| {
            // Without the answers, the user can still type a path.
            let Ok((Ok(page), default)) = asked.await else {
                return;
            };
            let mut recent: Vec<(String, usize)> = Vec::new();
            for session in page.sessions {
                let cwd = session.cwd.to_string_lossy().into_owned();
                if let Some((_, count)) = recent.iter_mut().find(|(other, _)| *other == cwd) {
                    *count += 1;
                } else if recent.len() < RECENT {
                    recent.push((cwd, 1));
                }
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.recent = recent;
                this.started(default, window, cx);
            });
        });
    }

    fn started(
        &mut self,
        default: Result<Listing, AgentError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let has_none = default == Err(AgentError::NoDirectory);
        self.default = default.ok().map(|listing| listing.path);
        let hint = match &self.default {
            Some(path) => readable(&path.to_string_lossy()),
            None => "~/code/project".to_string(),
        };
        self.input
            .update(cx, |input, cx| input.set_placeholder(hint, window, cx));
        if has_none && self.value(cx).is_none() {
            match self.recent.first().cloned() {
                Some((last, _)) => self.set(&last, window, cx),
                // The first session of this agent.
                None => self.open(cx),
            }
        }
        cx.notify();
    }

    fn set(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            input.set_value(path.to_string(), window, cx)
        });
        if self.is_open {
            self.look(cx);
        }
        cx.notify();
    }

    /// Chooses a directory. The panel shows what is in it.
    pub fn go(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.set(&path.to_string_lossy(), window, cx);
    }

    /// Chooses a directory, and the user goes on with the message.
    fn take(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.close(cx);
        self.go(path, window, cx);
        cx.emit(Done);
    }

    pub fn set_home(&mut self, home: PathBuf, cx: &mut Context<Self>) {
        self.home = Some(home);
        cx.notify();
    }

    fn short(&self, path: &Path) -> String {
        readable(&short_path(path, self.home.as_deref()))
    }

    /// Tab: the first name that fits takes the place of what is typed of it.
    fn complete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let first = self.shown.as_ref().ok().and_then(|shown| {
            let name = shown.names.first()?;
            Some(shown.path.join(name))
        });
        if let Some(path) = first {
            self.set(&format!("{}/", path.display()), window, cx);
        }
    }

    fn open(&mut self, cx: &mut Context<Self>) {
        self.is_open = true;
        self.look(cx);
        cx.notify();
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.is_open = false;
        cx.notify();
    }

    /// Lists the directory in the input.
    fn look(&mut self, cx: &mut Context<Self>) {
        let path = self.value(cx).or_else(|| self.default.clone());
        let text = path.map_or(HOME.to_string(), |path| path.to_string_lossy().into_owned());
        let agent = self.agent.clone();
        let shown = on_runtime(&self.plugin, async move { look(&*agent, text).await });
        // An answer for an earlier text is of no use.
        self._look = cx.spawn(async move |this, cx| {
            if let Ok(shown) = shown.await {
                let _ = this.update(cx, |this, cx| {
                    this.shown = shown;
                    cx.notify();
                });
            }
        });
    }

    /// The button with the name of the directory. A click opens and closes the panel.
    pub fn chip(this: &Entity<Self>, cx: &gpui::App) -> AnyElement {
        let (c, of) = (colors(cx), this.read(cx));
        let text = of.input.read(cx).value().trim().to_string();
        let path = match text.is_empty() {
            true => of.default.clone(),
            // Without the slash at its end.
            false => Some(Path::new(&text).components().collect()),
        };
        let (name, whole) = match &path {
            Some(path) => (of.short(path), readable(&path.to_string_lossy())),
            None => ("Choose a directory".to_string(), "None yet".to_string()),
        };
        let arrow = match of.is_open {
            true => IconName::ChevronUp,
            false => IconName::ChevronDown,
        };
        let to = this.clone();
        let shown = div()
            .id("chosen-directory")
            .role(Role::Label)
            .aria_label(whole)
            .max_w(u(320.))
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis_start()
            .child(name.clone());
        let button = chip(
            "choose-directory",
            icon(IconName::Folder, 13.),
            shown,
            Some(arrow),
            cx,
        )
        .accessibility_label("Choose the directory")
        .tooltip(name)
        .on_click(move |_, window, cx| {
            to.update(cx, |this, cx| match this.is_open {
                true => this.close(cx),
                false => {
                    this.open(cx);
                    this.input.update(cx, |input, cx| input.focus(window, cx));
                }
            });
        });
        let button = match of.is_open {
            true => button
                .border_color(c.text)
                .bg(c.bubble)
                .font_weight(FontWeight::MEDIUM),
            false => button,
        };
        button.into_any_element()
    }

    /// The names in the directory of the input.
    fn names(&self, cx: &mut Context<Self>) -> Div {
        let c = colors(cx);
        let column = v_flex().flex_1().min_w_0().p(u(6.));
        let shown = match &self.shown {
            Ok(shown) => shown,
            Err(error) => {
                let line = div().id("directory-error").role(Role::Alert);
                let line = line.aria_label(error.clone()).px(u(8.)).py(u(4.));
                return column.child(line.text_color(c.red).child(error.clone()));
            }
        };
        let whole = readable(&shown.path.to_string_lossy());
        let up = shown.parent.clone().map(|parent| {
            let name = format!("Up to {}", self.short(&parent));
            let content = h_flex()
                .w_full()
                .min_w_0()
                .gap(u(8.))
                .text_size(u(13.))
                .text_color(c.second)
                .child(icon(IconName::CornerLeftUp, 13.))
                .child(div().min_w_0().truncate().child(name));
            let up = cx.listener(move |this: &mut Self, _, window, cx| {
                this.go(&parent, window, cx);
            });
            look::row("up", "Up", false, content).on_click(up)
        });
        let count = shown.names.len();
        let rows = cx.processor(|this: &mut Self, range: std::ops::Range<usize>, _, cx| {
            range.filter_map(|at| this.row(at, cx)).collect::<Vec<_>>()
        });
        let names = (count > 0)
            .then(|| uniform_list("names", count, rows).h(u(30. * count.min(ROWS) as f32)));
        let note = match (count == 0, shown.is_cut) {
            (_, true) => Some("There are more. Type the start of the name."),
            (true, false) => Some("No directories in here."),
            _ => None,
        };
        let note = note.map(|note| {
            let line = div().px(u(8.)).py(u(4.)).text_size(u(12.));
            line.text_color(c.muted).child(note)
        });
        column
            .child(
                heading(format!("In {}", self.short(&shown.path)), cx)
                    .id("listed")
                    .role(Role::Label)
                    .aria_label(format!("In {whole}")),
            )
            .children(up)
            .children(names)
            .children(note)
    }

    fn row(&self, at: usize, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let shown = self.shown.as_ref().ok()?;
        let name = shown.names.get(at)?;
        let path = shown.path.join(name);
        let label = readable(name);
        let open = cx.listener(move |this: &mut Self, _, window, cx| this.go(&path, window, cx));
        let content = h_flex()
            .w_full()
            .min_w_0()
            .gap(u(8.))
            .text_size(u(13.))
            .child(icon(IconName::Folder, 13.))
            .child(div().flex_1().min_w_0().truncate().child(label.clone()));
        let row = look::row(("name", at), format!("Open {label}"), false, content);
        Some(row.on_click(open))
    }

    /// The directories of the last sessions, and the button that ends the choice.
    fn recent(&self, cx: &mut Context<Self>) -> Div {
        let c = colors(cx);
        let rows = self.recent.iter().take(ROWS).enumerate();
        let rows = rows.map(|(at, (cwd, count))| {
            let path = PathBuf::from(cwd);
            let short = self.short(&path);
            let take = cx.listener(move |this: &mut Self, _, window, cx| {
                this.take(&path, window, cx);
            });
            let count = match count {
                1 => "1 session".to_string(),
                n => format!("{n} sessions"),
            };
            let content = h_flex()
                .w_full()
                .min_w_0()
                .gap(u(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis_start()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(u(12.))
                        .child(short),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(u(11.))
                        .text_color(c.muted)
                        .child(count),
                );
            let label = format!("Recent {}", readable(cwd));
            look::row(("recent", at), label, false, content).on_click(take)
        });
        let rows: Vec<_> = rows.collect();
        let listed = self.shown.as_ref().ok().map(|shown| shown.path.clone());
        let name = listed.as_ref().map(|path| self.short(path));
        let done = cx.listener(move |this: &mut Self, _, window, cx| {
            if let Some(path) = listed.clone() {
                this.take(&path, window, cx);
            }
        });
        let done = button("use", format!("Use {}", name.clone().unwrap_or_default()))
            .primary()
            .max_w_full()
            .px(u(12.))
            .font_weight(FontWeight::MEDIUM)
            .accessibility_label("Use this directory")
            .disabled(name.is_none())
            .on_click(done);
        v_flex()
            .flex_1()
            .min_w_0()
            .p(u(6.))
            .child(heading("Recent".to_string(), cx))
            .children(rows)
            .child(div().flex_1())
            .child(
                h_flex()
                    .justify_end()
                    .pt(u(8.))
                    .px(u(4.))
                    .pb(u(2.))
                    .child(done),
            )
    }
}

/// The small title of a column.
fn heading(text: String, cx: &gpui::App) -> Div {
    h_flex()
        .h(u(24.))
        .px(u(8.))
        .text_size(u(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colors(cx).muted)
        .child(div().min_w_0().truncate().child(text))
}

/// A button below the input of a new session.
pub fn chip(
    id: &'static str,
    sign: impl IntoElement,
    text: impl IntoElement,
    arrow: Option<IconName>,
    cx: &gpui::App,
) -> Button {
    let c = colors(cx);
    let content = h_flex()
        .gap(u(6.))
        .text_size(u(12.))
        .child(sign)
        .child(text)
        .children(arrow.map(|arrow| icon(arrow, 12.).text_color(c.muted)));
    Button::new(id)
        .h(u(28.))
        .px(u(10.))
        .bg(c.ground)
        .child(content)
}

/// Looks like a [`chip`], but only says something.
pub fn fact(sign: IconName, text: impl Into<SharedString>, cx: &gpui::App) -> Div {
    let c = colors(cx);
    h_flex()
        .h(u(28.))
        .px(u(10.))
        .gap(u(6.))
        .rounded(u(6.))
        .border_1()
        .border_color(c.line)
        .text_size(u(12.))
        .text_color(c.second)
        .child(icon(sign, 13.))
        .child(div().max_w(u(220.)).truncate().child(text.into()))
}

impl Render for Directory {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_open {
            return div().into_any_element();
        }
        let c = colors(cx);
        // Before the window moves the keys to the next control.
        let complete = cx.listener(|this: &mut Self, event: &KeyDownEvent, window, cx| {
            let keys = &event.keystroke;
            if keys.key == "tab" && !keys.modifiers.modified() {
                this.complete(window, cx);
                cx.stop_propagation();
                window.prevent_default();
            }
        });
        let input = Input::new(&self.input)
            .small()
            .appearance(false)
            .font_family(cx.theme().mono_font_family.clone())
            .aria_label("Directory");
        let top = h_flex()
            .w_full()
            .h(u(38.))
            .px(u(12.))
            .gap(u(4.))
            .border_b_1()
            .border_color(c.line)
            .child(icon(IconName::Search, 14.).text_color(c.muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .capture_key_down(complete)
                    .child(input),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(u(11.))
                    .text_color(c.muted)
                    .child("Tab completes \u{b7} a dot shows hidden"),
            );
        let columns = h_flex()
            .w_full()
            .items_stretch()
            .child(self.names(cx).border_r_1().border_color(c.line))
            .child(self.recent(cx));
        v_flex()
            .id("directories")
            .w_full()
            .border_1()
            .border_color(c.edge)
            .rounded(u(10.))
            .child(top)
            .child(columns)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_fit() {
        let names = [".config", "Code", "code-old", "docs"];
        let shown = |begin| {
            let listing = Listing {
                path: "/h".into(),
                parent: Some("/".into()),
                names: names.map(String::from).to_vec(),
                is_cut: false,
            };
            Shown::new(listing, begin).names
        };
        assert_eq!(shown(""), ["Code", "code-old", "docs"]);
        assert_eq!(shown("co"), ["Code", "code-old"]);
        assert_eq!(shown(".c"), [".config"]);
        assert!(shown("x").is_empty());
    }
}
