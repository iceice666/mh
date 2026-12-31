use std::sync::Arc;

use contract_session::SessionId;
use contract_ui::{Action, Alert, Contribution, ContributionId, Prefs, Slot, ThemeChoice};
use gpui::{
    AnyElement, AnyView, AnyWindowHandle, App, AppContext as _, Bounds, Context, Entity, Global,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, Role,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, TitlebarOptions, WeakEntity,
    Window, WindowBounds, WindowOptions, div, px, size,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::command::{Command, CommandItem, CommandState};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::kbd::Kbd;
use gpui_component::notification::Notification;
use gpui_component::resizable::{ResizableState, h_resizable, resizable_panel, v_resizable};
use gpui_component::status_bar::StatusBar;
use gpui_component::tab::{Tab, TabBar};
use gpui_component::{
    ActiveTheme as _, Root, Selectable as _, Sizable as _, Theme, ThemeMode, WindowExt as _,
    h_flex, v_flex,
};
use tokio::sync::{mpsc, oneshot, watch};
use ui_native_api::ViewInfo;

use crate::commands::{self, Contributions, Side};
use crate::layout::{self, Layout, MAX, MIN};
use crate::{Invoked, Shared};

/// The window of the plugin, while there is one.
struct Open {
    window: AnyWindowHandle,
    /// The window owns it.
    shell: WeakEntity<Shell>,
}

impl Global for Open {}

/// The size of the text before a window changed it. The theme outlives the window, so
/// this is taken once.
struct DefaultTextSize(Pixels);

impl Global for DefaultTextSize {}

/// Opens the window. `released` gets a message when its content is gone.
pub fn open(
    invoke: mpsc::UnboundedSender<Invoked>,
    shared: Arc<Shared>,
    closed: mpsc::UnboundedSender<()>,
    released: oneshot::Sender<()>,
    cx: &mut App,
) -> Task<anyhow::Result<()>> {
    let bounds = Bounds::centered(None, size(px(1100.), px(760.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("mh".into()),
            ..TitlebarOptions::default()
        }),
        window_min_size: Some(size(px(480.), px(320.))),
        app_id: Some("mh".into()),
        ..WindowOptions::default()
    };
    let opening = cx.open_window(options, move |window, cx| {
        let on_close = closed.clone();
        window.on_window_should_close(cx, move |_, _| {
            let _ = on_close.send(());
            true
        });
        let shell = cx.new(|cx| Shell::new(invoke, shared, closed, window, cx));
        cx.observe_release(&shell, move |_, _| {
            let _ = released.send(());
        })
        .detach();
        let window_ = window.window_handle();
        cx.set_global(Open {
            window: window_,
            shell: shell.downgrade(),
        });
        cx.new(|cx| Root::new(shell, window, cx))
    });
    cx.spawn(async move |cx| {
        opening.await?;
        cx.update(|cx| cx.activate(true));
        Ok(())
    })
}

pub fn close(cx: &mut App) {
    if cx.has_global::<Open>() {
        let open = cx.remove_global::<Open>();
        // An error means that the user has closed it.
        let _ = open
            .window
            .update(cx, |_, window, _| window.remove_window());
    }
}

/// Does nothing when there is no window.
pub fn update(cx: &mut App, change: impl FnOnce(&mut Shell, &mut Window, &mut Context<Shell>)) {
    let Some(open) = cx.try_global::<Open>() else {
        return;
    };
    let (window, shell) = (open.window, open.shell.clone());
    let _ = window.update(cx, |_, window, cx| {
        shell.update(cx, |shell, cx| change(shell, window, cx))
    });
}

/// The content of the window, for a view inside of it. A view cannot use [`update`]:
/// the window is busy while one of its views handles something.
pub fn shell(cx: &App) -> Option<WeakEntity<Shell>> {
    cx.try_global::<Open>().map(|open| open.shell.clone())
}

pub fn remove_view(cx: &mut App, id: &ContributionId) {
    update(cx, |shell, _, cx| {
        shell.views.retain(|placed| placed.id != *id);
        cx.notify();
    });
    let Some(window) = cx.try_global::<Open>().map(|open| open.window) else {
        return;
    };
    let _ = window.update(cx, |_, window, cx| {
        // The last frame still holds parts of the view, and a window that is covered
        // does not draw the next one by itself.
        window.draw(cx).clear(cx);
        // That frame was not shown.
        window.refresh();
    });
}

/// Brings the window to the user, who is in another program.
pub fn to_front(cx: &mut App) {
    cx.activate(true);
    update(cx, |_, window, _| window.activate_window());
}

pub fn notify(text: String, is_error: bool, window: &mut Window, cx: &mut App) {
    // The notification itself says nothing to a screen reader, so its text is a part of
    // its content, with a label.
    let role = match is_error {
        true => Role::Alert,
        false => Role::Status,
    };
    let said = text.clone();
    let content = move |_: &mut Notification, _: &mut Window, _: &mut Context<Notification>| {
        let line = div().id("text").role(role).aria_label(said.clone());
        line.child(said.clone()).into_any_element()
    };
    let note = match is_error {
        true => Notification::error(text).content(content),
        false => Notification::info(text).content(content),
    };
    // An error stays until the user has seen it.
    window.push_notification(note.autohide(!is_error), cx);
}

struct Placed {
    slot: Slot,
    plugin: String,
    id: ContributionId,
    info: ViewInfo,
    view: AnyView,
}

/// The settings, while they cover the window.
struct SettingsOpen {
    /// The name of the page in front. `None` is the first one.
    page: Option<String>,
    search: Entity<InputState>,
    _search: Subscription,
}

/// The content of the window.
pub struct Shell {
    /// Sorted by the plugin.
    views: Vec<Placed>,
    pub(crate) contributions: Contributions,
    layout: Layout,
    /// The two sides and the conversation between them.
    columns: Entity<ResizableState>,
    /// The columns, and the panel below them.
    rows: Entity<ResizableState>,
    /// Which of left, right and bottom the last frame showed. Only these have a size
    /// that the user chose.
    shown: [bool; 3],
    settings: Option<SettingsOpen>,
    /// The command that gets the next keys as its shortcut.
    pub(crate) recording: Option<String>,
    prefs: Prefs,
    /// The size of the text before the user chose one.
    font_size: Pixels,
    palette: Option<Entity<CommandState>>,
    shared: Arc<Shared>,
    session: watch::Receiver<Option<SessionId>>,
    invoke: mpsc::UnboundedSender<Invoked>,
    closed: mpsc::UnboundedSender<()>,
    _keys: Subscription,
    _appearance: Subscription,
    _prefs: Task<()>,
}

/// The groups of the settings pages, in their order. Other groups come after them.
const GROUPS: [&str; 3] = ["Window", "Agent", "Sessions"];

impl Shell {
    fn new(
        invoke: mpsc::UnboundedSender<Invoked>,
        shared: Arc<Shared>,
        closed: mpsc::UnboundedSender<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let this = cx.weak_entity();
        // Before the text fields, so that a shortcut works everywhere.
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            let typed = event.keystroke.clone();
            let used = this.update(cx, |shell, cx| shell.key(&typed, window, cx));
            if used.unwrap_or(false) {
                cx.stop_propagation();
            }
        });
        let appearance = cx.observe_window_appearance(window, |shell, window, cx| {
            if shell.prefs.appearance.theme == ThemeChoice::System {
                Theme::sync_system_appearance(Some(window), cx);
            }
        });
        let mut changes = shared.prefs.subscribe();
        let follow = cx.spawn_in(window, async move |shell, cx| {
            loop {
                let prefs = changes.borrow_and_update().clone();
                let applied = shell.update_in(cx, |shell, window, cx| {
                    shell.set_prefs(prefs, window, cx);
                });
                if applied.is_err() || changes.changed().await.is_err() {
                    return;
                }
            }
        });
        let layout = shared.state(layout::KEY);
        let layout = layout.and_then(|layout| serde_json::from_value(layout).ok());
        if let Some(problem) = shared.problem.clone() {
            // The window can show a notification only when it is complete.
            cx.defer_in(window, |_, window, cx| notify(problem, true, window, cx));
        }
        Self {
            views: Vec::new(),
            contributions: Contributions::default(),
            layout: layout.unwrap_or_default(),
            columns: cx.new(|_| ResizableState::default()),
            rows: cx.new(|_| ResizableState::default()),
            shown: [false; 3],
            settings: None,
            recording: None,
            prefs: Prefs::default(),
            font_size: {
                if !cx.has_global::<DefaultTextSize>() {
                    let size = cx.theme().font_size;
                    cx.set_global(DefaultTextSize(size));
                }
                cx.global::<DefaultTextSize>().0
            },
            palette: None,
            session: shared.session.subscribe(),
            shared,
            invoke,
            closed,
            _keys: keys,
            _appearance: appearance,
            _prefs: follow,
        }
    }

    /// Takes over the settings of the window.
    fn set_prefs(&mut self, prefs: Prefs, window: &mut Window, cx: &mut Context<Self>) {
        match prefs.appearance.theme {
            ThemeChoice::System => Theme::sync_system_appearance(Some(window), cx),
            ThemeChoice::Light => Theme::change(ThemeMode::Light, Some(window), cx),
            ThemeChoice::Dark => Theme::change(ThemeMode::Dark, Some(window), cx),
        }
        let size = prefs.appearance.font_size.filter(|size| size.is_finite());
        let size = size.map(|size| px(size.clamp(10.0, 28.0)));
        Theme::global_mut(cx).font_size = size.unwrap_or(self.font_size);
        self.contributions.set_keys(prefs.shortcuts.clone());
        self.prefs = prefs;
        window.refresh();
        cx.notify();
    }

    fn save_layout(&self) {
        if let Ok(layout) = serde_json::to_value(&self.layout) {
            self.shared.set_state(layout::KEY, layout);
        }
    }

    pub fn add_view(
        &mut self,
        id: ContributionId,
        plugin: String,
        slot: Slot,
        info: ViewInfo,
        view: AnyView,
        cx: &mut Context<Self>,
    ) {
        self.views.push(Placed {
            slot,
            plugin,
            id,
            info,
            view,
        });
        self.views
            .sort_by(|a, b| (&a.plugin, &a.id).cmp(&(&b.plugin, &b.id)));
        cx.notify();
    }

    /// Opens or closes a side or the panel.
    pub fn toggle(&mut self, slot: Slot, cx: &mut Context<Self>) {
        if let Some(pane) = self.layout.pane_mut(slot) {
            pane.open = !pane.open;
            self.save_layout();
            cx.notify();
        }
    }

    /// Brings the view with this name to the front, and opens what it is in.
    pub fn reveal(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(slot) = self
            .views
            .iter()
            .find(|v| v.info.name == name)
            .map(|v| v.slot)
        else {
            return;
        };
        if slot == Slot::Settings {
            return self.open_settings(Some(name.to_string()), window, cx);
        }
        if let Some(pane) = self.layout.pane_mut(slot) {
            pane.open = true;
        }
        let tabs = &mut self.layout.tabs;
        tabs.insert(layout::name(slot).to_string(), name.to_string());
        self.save_layout();
        cx.notify();
    }

    pub fn open_settings(
        &mut self,
        page: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(open) = &mut self.settings {
            open.page = page.or(open.page.take());
            return cx.notify();
        }
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search the settings"));
        let on_search = cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        self.settings = Some(SettingsOpen {
            page,
            search,
            _search: on_search,
        });
        cx.notify();
    }

    pub fn close_settings(&mut self, cx: &mut Context<Self>) {
        self.settings = None;
        self.recording = None;
        cx.notify();
    }

    /// Something happened in a session. What the user gets depends on what the user
    /// looks at.
    pub fn alert(&mut self, alert: Alert, window: &mut Window, cx: &mut Context<Self>) {
        let is_front = window.is_window_active();
        if is_front && self.session.borrow().as_ref() == Some(&alert.session) {
            return;
        }
        if !is_front && self.prefs.notifications.wants(alert.kind) {
            let (shared, session) = (self.shared.clone(), alert.session.clone());
            let clicked = Box::new(move || {
                let to = shared.clone();
                shared.ui.send(move |cx| {
                    to_front(cx);
                    to.session.send_replace(Some(session));
                });
            });
            let notifier = self.shared.notifier.clone();
            if notifier.show(&alert.title, &alert.body, clicked).is_ok() {
                return;
            }
        }
        notify(
            format!("{}: {}", alert.title, alert.body),
            false,
            window,
            cx,
        );
    }

    pub fn add(&mut self, new: Contribution, cx: &mut Context<Self>) {
        self.contributions.add(new);
        cx.notify();
    }

    pub fn remove(&mut self, id: &ContributionId, cx: &mut Context<Self>) {
        self.contributions.remove(id);
        cx.notify();
    }

    pub fn set_feed(&mut self, all: Vec<Contribution>, cx: &mut Context<Self>) {
        self.contributions.set_agent(all);
        cx.notify();
    }

    fn invoke(&self, side: Side, id: ContributionId, mut action: Action) {
        action.session = self.session.borrow().clone();
        let _ = self.invoke.send(Invoked { side, id, action });
    }

    /// Returns whether the key was a shortcut.
    fn key(
        &mut self,
        typed: &gpui::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(name) = self.recording.take() {
            // Escape leaves the shortcut as it is. A key alone is not a shortcut.
            let has_modifier = typed.modifiers.modified();
            if typed.key != "escape" && has_modifier {
                let mut prefs = self.prefs.clone();
                prefs.shortcuts.insert(name, commands::text(typed));
                self.shared.set_prefs(prefs);
            } else if typed.key != "escape" {
                self.recording = Some(name);
            }
            cx.notify();
        } else if commands::is(typed, commands::COMMANDS) {
            match self.palette {
                Some(_) => self.close_palette(cx),
                None => self.open_palette(window, cx),
            }
        } else if commands::is(typed, commands::QUIT) {
            let _ = self.closed.send(());
        } else if let Some((side, id, action)) = self.contributions.for_keys(typed) {
            self.invoke(side, id, action);
        } else if typed.key == "escape" && self.palette.is_some() {
            self.close_palette(cx);
        } else if typed.key == "escape" && self.settings.is_some() {
            self.close_settings(cx);
        } else {
            return false;
        }
        true
    }

    fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = cx.new(|cx| CommandState::new(window, cx));
        state.update(cx, |state, cx| state.focus(window, cx));
        self.palette = Some(state);
        cx.notify();
    }

    fn close_palette(&mut self, cx: &mut Context<Self>) {
        self.palette = None;
        cx.notify();
    }

    fn palette(&self, state: &Entity<CommandState>, cx: &mut Context<Self>) -> AnyElement {
        let mut items = Vec::new();
        let mut targets = Vec::new();
        for (side, id, command) in self.contributions.commands() {
            let keys = self.contributions.keys_of(command);
            let title = command.title.clone();
            let item = CommandItem::new().label(title.clone());
            items.push(match keys {
                None => item,
                Some(keys) => item.child(move |_, _| {
                    let row = h_flex().w_full().justify_between();
                    row.child(title.clone()).child(Kbd::new(keys.clone()))
                }),
            });
            targets.push((side, id.clone(), command.action.clone()));
        }
        let this = cx.weak_entity();
        let list = Command::new(state)
            .items(items)
            .placeholder("Run a command")
            .on_confirm(move |at, _, cx| {
                let Some((side, id, action)) = targets.get(at.row).cloned() else {
                    return;
                };
                let _ = this.update(cx, |shell, cx| {
                    shell.invoke(side, id, action);
                    shell.close_palette(cx);
                });
            });
        let backdrop = div().id("commands").absolute().inset_0().occlude();
        let close = cx.listener(|shell: &mut Self, _, _, cx| shell.close_palette(cx));
        backdrop
            .flex()
            .justify_center()
            .items_start()
            .pt(px(80.))
            .bg(cx.theme().overlay)
            .on_any_mouse_down(close)
            .child(
                div()
                    .id("commands-list")
                    .occlude()
                    .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
                    .w(px(560.))
                    .rounded(cx.theme().radius_lg)
                    .bg(cx.theme().popover)
                    .child(list),
            )
            .into_any_element()
    }

    fn slot(&self, slot: Slot) -> Vec<&Placed> {
        self.views.iter().filter(|p| p.slot == slot).collect()
    }

    /// The views of a slot, with tabs when there are several.
    fn tabbed(&self, slot: Slot, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let views = self.slot(slot);
        let wanted = self.layout.tabs.get(layout::name(slot));
        let front = views.iter().position(|v| Some(&v.info.name) == wanted);
        let front = front.unwrap_or(0);
        let bar = (views.len() > 1).then(|| {
            let names: Vec<String> = views.iter().map(|v| v.info.name.clone()).collect();
            let choose = cx.listener(move |shell: &mut Self, at: &usize, _, cx| {
                if let Some(name) = names.get(*at) {
                    let tabs = &mut shell.layout.tabs;
                    tabs.insert(layout::name(slot).to_string(), name.clone());
                    shell.save_layout();
                    cx.notify();
                }
            });
            let tabs = views.iter().map(|v| Tab::new().label(v.info.title.clone()));
            TabBar::new(layout::name(slot))
                .underline()
                .small()
                .selected_index(front)
                .on_click(choose)
                .children(tabs)
        });
        let view = views.get(front).map(|placed| placed.view.clone());
        v_flex()
            .size_full()
            .min_w_0()
            .children(bar)
            .child(div().flex_1().min_h_0().children(view))
    }

    /// The sides, the conversation and the panel, with borders that the user can drag.
    fn body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let wants = |slot: Slot| {
            let is_open = self.layout.pane(slot).is_some_and(|pane| pane.open);
            is_open && !self.slot(slot).is_empty()
        };
        let width = window.viewport_size().width.as_f32();
        let sides = (wants(Slot::SidebarLeft), wants(Slot::SidebarRight));
        let (left, right) = self.layout.sides(width, sides.0, sides.1);
        let bottom = wants(Slot::PanelBottom);
        self.shown = [left, right, bottom];

        let limits = px(MIN)..px(MAX);
        let left_views = self.slot(Slot::SidebarLeft).into_iter();
        let left_views: Vec<AnyView> = left_views.map(|placed| placed.view.clone()).collect();
        let this = cx.weak_entity();
        let resized = move |which: fn(&mut Shell, &[Pixels])| {
            let this = this.clone();
            move |state: &Entity<ResizableState>, _: &mut Window, cx: &mut App| {
                let sizes = state.read(cx).sizes().clone();
                let _ = this.update(cx, |shell, _| {
                    which(shell, &sizes);
                    shell.save_layout();
                });
            }
        };
        let columns = h_resizable("columns")
            .with_state(&self.columns)
            .child(
                resizable_panel()
                    .size(px(self.layout.left.size()))
                    .size_range(limits.clone())
                    .fixed()
                    .visible(left)
                    .child(v_flex().size_full().children(left_views)),
            )
            .child(resizable_panel().child(self.tabbed(Slot::WorkspaceTabs, cx)))
            .child(
                resizable_panel()
                    .size(px(self.layout.right.size()))
                    .size_range(limits.clone())
                    .fixed()
                    .visible(right)
                    .child(self.tabbed(Slot::SidebarRight, cx)),
            )
            .on_resize(resized(|shell, sizes| {
                if let (true, Some(size)) = (shell.shown[0], sizes.first()) {
                    shell.layout.left.size = size.as_f32();
                }
                if let (true, Some(size)) = (shell.shown[1], sizes.get(2)) {
                    shell.layout.right.size = size.as_f32();
                }
            }));
        v_resizable("rows")
            .with_state(&self.rows)
            .child(resizable_panel().child(columns))
            .child(
                resizable_panel()
                    .size(px(self.layout.bottom.size()))
                    .size_range(limits)
                    .fixed()
                    .visible(bottom)
                    .child(self.tabbed(Slot::PanelBottom, cx)),
            )
            .on_resize(resized(|shell, sizes| {
                if let (true, Some(size)) = (shell.shown[2], sizes.get(1)) {
                    shell.layout.bottom.size = size.as_f32();
                }
            }))
    }

    /// The switches of the sides and of the panel, and the views of the title bar.
    fn title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let switches = layout::PANES.into_iter().filter_map(|slot| {
            // A slot without a view has no switch.
            if self.slot(slot).is_empty() {
                return None;
            }
            let pane = self.layout.pane(slot)?;
            let (verb, title) = (if pane.open { "Hide" } else { "Show" }, layout::title(slot));
            let toggle = cx.listener(move |shell: &mut Self, _, _, cx| shell.toggle(slot, cx));
            let short = match slot {
                Slot::SidebarLeft => "Sessions",
                Slot::SidebarRight => "Side",
                _ => "Panel",
            };
            let button = Button::new(layout::name(slot))
                .label(short)
                .ghost()
                .xsmall();
            let button = button.accessibility_label(format!("{verb} the {title}"));
            Some(button.selected(pane.open).on_click(toggle))
        });
        let views = self.slot(Slot::Titlebar).into_iter();
        let views: Vec<AnyView> = views.map(|placed| placed.view.clone()).collect();
        let settings = cx.listener(|shell: &mut Self, _, window, cx| {
            shell.open_settings(None, window, cx);
        });
        let has_pages = !self.slot(Slot::Settings).is_empty();
        let settings = has_pages.then(|| {
            let button = Button::new("open-settings")
                .label("Settings")
                .ghost()
                .xsmall();
            button.on_click(settings)
        });
        h_flex()
            .w_full()
            .flex_none()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .children(switches)
            .child(h_flex().flex_1().min_w_0().justify_center().children(views))
            .children(settings)
    }

    /// The pages of the settings in their order: the group, then the plugin.
    fn pages(&self) -> Vec<&Placed> {
        let mut pages = self.slot(Slot::Settings);
        let place = |page: &&Placed| {
            let group = page.info.group.as_deref().unwrap_or_default();
            let known = GROUPS.iter().position(|known| *known == group);
            (known.unwrap_or(GROUPS.len()), group.to_string())
        };
        pages.sort_by_key(place);
        pages
    }

    /// The settings: the list of the pages, and the page in front.
    fn settings(&self, open: &SettingsOpen, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (border, muted) = (theme.border, theme.muted_foreground);
        let query = open.search.read(cx).value().trim().to_lowercase();
        let pages = self.pages();
        let listed: Vec<&&Placed> = pages
            .iter()
            .filter(|page| page.info.title.to_lowercase().contains(&query))
            .collect();
        let front = listed
            .iter()
            .find(|page| Some(&page.info.name) == open.page.as_ref());
        let front = front.or(listed.first()).copied();
        let mut list = v_flex().gap_1();
        let mut group = None;
        for (at, page) in listed.iter().enumerate() {
            if page.info.group != group {
                group = page.info.group.clone();
                let heading = div().pt_2().text_xs().text_color(muted);
                list = list.children(group.clone().map(|group| heading.child(group)));
            }
            let name = page.info.name.clone();
            let show = cx.listener(move |shell: &mut Self, _, _, cx| {
                if let Some(open) = &mut shell.settings {
                    open.page = Some(name.clone());
                }
                shell.recording = None;
                cx.notify();
            });
            let is_front = front.is_some_and(|front| front.id == page.id);
            let button = Button::new(("page", at)).label(page.info.title.clone());
            let button = button.ghost().small().w_full().justify_start();
            list = list.child(button.selected(is_front).on_click(show));
        }
        let close = cx.listener(|shell: &mut Self, _, _, cx| shell.close_settings(cx));
        let back = Button::new("close-settings").label("Back").ghost().small();
        let back = back.accessibility_label("Close the settings");
        let nothing = listed.is_empty().then(|| {
            let text = "No page has this in its title.";
            let line = div().id("no-page").role(Role::Status).aria_label(text);
            line.text_sm().text_color(muted).child(text)
        });
        h_flex()
            .id("settings")
            .role(Role::Group)
            .aria_label("Settings")
            .size_full()
            .items_start()
            .child(
                v_flex()
                    .w(px(240.))
                    .flex_none()
                    .h_full()
                    .gap_2()
                    .p_2()
                    .border_r_1()
                    .border_color(border)
                    .child(h_flex().child(back.on_click(close)))
                    .child(
                        Input::new(&open.search)
                            .small()
                            .aria_label("Search the settings"),
                    )
                    .child(list)
                    .children(nothing),
            )
            .child(
                div()
                    .id("settings-page")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_y_scroll()
                    .children(front.map(|page| page.view.clone())),
            )
            .into_any_element()
    }

    fn status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut bar = StatusBar::new();
        for placed in self.slot(Slot::Statusbar) {
            bar = bar.left(placed.view.clone());
        }
        for (i, (side, id, item)) in self.contributions.status_items().enumerate() {
            bar = match item.action.clone() {
                None => {
                    let text = div().id(("status", i)).role(Role::Status);
                    bar.right(text.aria_label(item.text.clone()).child(item.text.clone()))
                }
                Some(action) => {
                    let id = id.clone();
                    let click = cx.listener(move |shell: &mut Self, _, _, _| {
                        shell.invoke(side, id.clone(), action.clone());
                    });
                    let button = Button::new(("status", i)).label(item.text.clone());
                    bar.right(button.ghost().xsmall().on_click(click))
                }
            };
        }
        let open = cx.listener(|shell: &mut Self, _, window, cx| shell.open_palette(window, cx));
        let button = Button::new("open-commands").label("Commands");
        bar.right(button.ghost().xsmall().on_click(open))
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette.clone();
        let palette = palette.map(|state| self.palette(&state, cx));
        let content = match &self.settings {
            Some(open) => self.settings(open, cx),
            None => v_flex()
                .size_full()
                .child(self.title_bar(cx))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .child(self.body(window, cx)),
                )
                .into_any_element(),
        };
        v_flex()
            .size_full()
            .relative()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(div().flex_1().min_h_0().w_full().child(content))
            .child(self.status_bar(cx))
            .children(palette)
    }
}
