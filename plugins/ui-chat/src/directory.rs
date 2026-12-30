//! The choice of the directory for a new session. The files can be on another machine,
//! so the agent lists them.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use contract_agent::{AgentError, AgentService, Listing, MAX_PAGE};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Role, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div, prelude::FluentBuilder as _, px, uniform_list,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, h_flex, v_flex,
};
use mh_core::Context as Plugin;
use ui_native_api::on_runtime;

use crate::transcript::readable;

/// How many directories of earlier sessions the menu offers.
const RECENT: usize = 10;
const HOME: &str = "~";

/// The user is done with the directory and wants to write the message.
pub struct Done;

pub struct Directory {
    plugin: Plugin,
    agent: Arc<dyn AgentService>,
    input: Entity<InputState>,
    /// The directories of the last sessions.
    recent: Vec<String>,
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
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Directory"));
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
            let mut recent: Vec<String> = Vec::new();
            for session in page.sessions {
                let cwd = session.cwd.to_string_lossy().into_owned();
                if recent.len() < RECENT && !recent.contains(&cwd) {
                    recent.push(cwd);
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
            None => "Directory, like ~/code/project".to_string(),
        };
        self.input
            .update(cx, |input, cx| input.set_placeholder(hint, window, cx));
        if has_none && self.value(cx).is_none() {
            match self.recent.first().cloned() {
                Some(last) => self.set(&last, window, cx),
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

    fn go(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.set(&path.to_string_lossy(), window, cx);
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

    fn recent(&self, cx: &mut Context<Self>) -> AnyElement {
        let (this, recent) = (cx.weak_entity(), self.recent.clone());
        let button = Button::new("recent").label("Recent").ghost().small();
        let menu = button.disabled(recent.is_empty());
        let menu = menu.dropdown_menu(move |menu, _, _| {
            let mut menu = menu.scrollable(true);
            for cwd in &recent {
                let (this, new) = (this.clone(), cwd.clone());
                let item = PopupMenuItem::new(readable(cwd));
                menu = menu.item(item.on_click(move |_, window, cx| {
                    let _ = this.update(cx, |this, cx| this.set(&new, window, cx));
                }));
            }
            menu
        });
        menu.into_any_element()
    }

    fn browser(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (border, danger, muted) = (theme.border, theme.danger, theme.muted_foreground);
        let panel = v_flex()
            .id("directories")
            .gap_1()
            .p_2()
            .border_1()
            .border_color(border)
            .rounded_md()
            .text_sm();
        let shown = match &self.shown {
            Ok(shown) => shown,
            Err(error) => {
                let line = div().id("directory-error").role(Role::Alert);
                let line = line.aria_label(error.clone()).text_color(danger);
                return panel.child(line.child(error.clone())).into_any_element();
            }
        };
        let path = readable(&shown.path.to_string_lossy());
        let parent = shown.parent.clone();
        let up = cx.listener(move |this: &mut Self, _, window, cx| {
            if let Some(parent) = &parent {
                this.go(parent, window, cx);
            }
        });
        let up = Button::new("up").label("Up").ghost().small().on_click(up);
        let listed = shown.path.clone();
        let on_choose = cx.listener(move |this: &mut Self, _, window, cx| {
            this.close(cx);
            this.go(&listed, window, cx);
            cx.emit(Done);
        });
        let choose = Button::new("choose").label("Use this directory").small();
        let line = div()
            .id("listed")
            .role(Role::Label)
            .aria_label(format!("In {path}"));
        let rows = cx.processor(|this: &mut Self, range: std::ops::Range<usize>, _, cx| {
            range.filter_map(|at| this.row(at, cx)).collect::<Vec<_>>()
        });
        let note = match (shown.names.is_empty(), shown.is_cut) {
            (_, true) => Some("There are more. Type the start of the name"),
            (true, false) => Some("No directories in here"),
            _ => None,
        };
        panel
            .child(
                h_flex()
                    .gap_2()
                    .child(up.disabled(shown.parent.is_none()))
                    .child(line.flex_1().min_w_0().truncate().child(path))
                    .child(choose.outline().on_click(on_choose)),
            )
            .when(!shown.names.is_empty(), |panel| {
                panel.child(uniform_list("names", shown.names.len(), rows).h(px(180.)))
            })
            .children(note.map(|note| div().text_color(muted).child(note)))
            .into_any_element()
    }

    fn row(&self, at: usize, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let shown = self.shown.as_ref().ok()?;
        let name = shown.names.get(at)?;
        let path = shown.path.join(name);
        let label = readable(name);
        let open = cx.listener(move |this: &mut Self, _, window, cx| this.go(&path, window, cx));
        let button = Button::new(("name", at)).ghost().small().w_full();
        let button = button.accessibility_label(format!("Open {label}"));
        let text = div().flex_1().min_w_0().truncate().child(label);
        // The button centers what does not fill it.
        Some(button.on_click(open).child(h_flex().w_full().child(text)))
    }
}

impl Render for Directory {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let browse = cx.listener(|this: &mut Self, _, _, cx| match this.is_open {
            true => this.close(cx),
            false => this.open(cx),
        });
        let browse = Button::new("browse").label("Browse").on_click(browse);
        let browse = browse.ghost().small().selected(self.is_open);
        let input = Input::new(&self.input).small().aria_label("Directory");
        let row = h_flex().gap_2().child(div().flex_1().child(input));
        v_flex()
            .gap_2()
            .when(self.is_open, |all| all.child(self.browser(cx)))
            .child(row.child(browse.ghost().small()).child(self.recent(cx)))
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
