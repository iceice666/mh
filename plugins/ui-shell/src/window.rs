use std::collections::HashMap;
use std::sync::Arc;

use contract_session::SessionId;
use contract_ui::{Action, Alert, Contribution, ContributionId, Prefs, Slot, ThemeChoice};
use gpui::{
    AnyView, AnyWindowHandle, App, AppContext as _, Bounds, Context, Entity, Global,
    InteractiveElement as _, IntoElement, ParentElement as _, Role,
    StatefulInteractiveElement as _, Subscription, Task, TitlebarOptions, WeakEntity, Window,
    WindowBounds, WindowOptions, div, point, px, size,
};
use gpui_component::command::CommandState;
use gpui_component::input::{InputEvent, InputState};
use gpui_component::notification::Notification;
use gpui_component::resizable::ResizableState;
use gpui_component::{Root, Theme, ThemeMode, WindowExt as _};
use tokio::sync::{mpsc, oneshot, watch};
use ui_native_api::{Badge, ViewInfo, look};

use crate::commands::{self, Contributions, Side};
use crate::layout::{self, Layout};
use crate::{Invoked, Shared};

/// The window of the plugin, while there is one.
struct Open {
    window: AnyWindowHandle,
    /// The window owns it.
    shell: WeakEntity<Shell>,
}

impl Global for Open {}

/// Opens the window. `released` gets a message when its content is gone.
pub fn open(
    invoke: mpsc::UnboundedSender<Invoked>,
    shared: Arc<Shared>,
    closed: mpsc::UnboundedSender<()>,
    released: oneshot::Sender<()>,
    cx: &mut App,
) -> Task<anyhow::Result<()>> {
    look::set_native(shared.native, cx);
    // On a smaller display it is as large as there is room.
    let bounds = Bounds::centered(None, size(px(1440.), px(900.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        // The window draws its own title bar, with the buttons of macOS in it.
        titlebar: Some(TitlebarOptions {
            title: Some("mh".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(12.), px(13.))),
        }),
        app_owns_titlebar_drag: true,
        window_min_size: Some(size(px(480.), px(320.))),
        app_id: Some("mh".into()),
        window_background: if shared.native && cfg!(target_os = "macos") {
            gpui::WindowBackgroundAppearance::Blurred
        } else {
            gpui::WindowBackgroundAppearance::Opaque
        },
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

pub struct Placed {
    pub slot: Slot,
    pub plugin: String,
    pub id: ContributionId,
    pub info: ViewInfo,
    pub view: AnyView,
}

/// The settings, while they cover the window.
pub struct SettingsOpen {
    /// The name of the page in front. `None` is the first one.
    pub page: Option<String>,
    pub search: Entity<InputState>,
    _search: Subscription,
}

/// The content of the window. `frame.rs` draws it.
pub struct Shell {
    /// In the order of their tabs.
    views: Vec<Placed>,
    pub panels: Vec<Placed>,
    /// What stands next to the title of a view, by its name.
    pub badges: HashMap<String, Badge>,
    pub contributions: Contributions,
    pub layout: Layout,
    /// The two sides and the conversation between them.
    pub columns: Entity<ResizableState>,
    /// The columns, and the panel below them.
    pub rows: Entity<ResizableState>,
    /// Which of left, right and bottom the last frame showed. Only these have a size
    /// that the user chose.
    pub shown: [bool; 3],
    pub native: bool,
    /// Temporarily lay the sessions over a workspace too narrow for a column.
    pub reveal_left: bool,
    /// A request to see a right tab that the window hid for lack of space.
    /// This never changes the saved width or visibility of the left sidebar.
    pub reveal_right: bool,
    pub settings: Option<SettingsOpen>,
    /// The command that gets the next keys as its shortcut.
    pub recording: Option<String>,
    pub prefs: Prefs,
    pub palette: Option<Entity<CommandState>>,
    shared: Arc<Shared>,
    session: watch::Receiver<Option<SessionId>>,
    invoke: mpsc::UnboundedSender<Invoked>,
    closed: mpsc::UnboundedSender<()>,
    _keys: Subscription,
    _appearance: Subscription,
    _prefs: Task<()>,
    _session: Task<()>,
}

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
                shell.set_theme(window, cx);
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
        // A new session has another layout than one that exists.
        let mut shown = shared.session.subscribe();
        let session = cx.spawn(async move |shell, cx| {
            while shown.changed().await.is_ok() {
                if shell
                    .update(cx, |shell, cx| {
                        if shell.native {
                            shell.workspace("chat");
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
        });
        let layout = shared.state(layout::KEY);
        let layout = layout.and_then(|layout| serde_json::from_value(layout).ok());
        let mut layout = Layout::initial(shared.native, layout);
        if shared.native {
            let start = if shared.session.borrow().is_none() {
                "inbox"
            } else {
                "chat"
            };
            layout
                .tabs
                .insert(layout::name(Slot::WorkspaceTabs).into(), start.into());
            shared.workspace.send_replace(start.to_string());
        }
        if let Some(problem) = shared.problem.clone() {
            // The window can show a notification only when it is complete.
            cx.defer_in(window, |_, window, cx| notify(problem, true, window, cx));
        }
        Self {
            views: Vec::new(),
            panels: Vec::new(),
            badges: HashMap::new(),
            contributions: Contributions::default(),
            layout,
            native: shared.native,
            columns: cx.new(|_| ResizableState::default()),
            rows: cx.new(|_| ResizableState::default()),
            shown: [false; 3],
            reveal_left: false,
            reveal_right: false,
            settings: None,
            recording: None,
            prefs: Prefs::default(),
            palette: None,
            session: shared.session.subscribe(),
            shared,
            invoke,
            closed,
            _keys: keys,
            _appearance: appearance,
            _prefs: follow,
            _session: session,
        }
    }

    /// Takes over the settings of the window.
    fn set_prefs(&mut self, prefs: Prefs, window: &mut Window, cx: &mut Context<Self>) {
        self.contributions.set_keys(prefs.shortcuts.clone());
        self.prefs = prefs;
        self.publish_commands();
        self.set_theme(window, cx);
        window.refresh();
        cx.notify();
    }

    /// Tells the plugins of the window which commands there are, and with which keys.
    fn publish_commands(&self) {
        self.shared
            .commands
            .send_replace(self.contributions.command_list());
    }

    fn set_theme(&self, window: &mut Window, cx: &mut Context<Self>) {
        let appearance = &self.prefs.appearance;
        match appearance.theme {
            ThemeChoice::System => Theme::sync_system_appearance(Some(window), cx),
            ThemeChoice::Light => Theme::change(ThemeMode::Light, Some(window), cx),
            ThemeChoice::Dark => Theme::change(ThemeMode::Dark, Some(window), cx),
        }
        look::set_text_size(appearance.font_size, cx);
        if cfg!(target_os = "macos") && self.native {
            // The component root paints this token behind the whole window. Only
            // the sidebar and title bar let the system material show through.
            let theme = Theme::global_mut(cx);
            theme.tokens.background = theme.background.alpha(0.).into();
        }
    }

    pub fn save_layout(&self) {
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
        let place = |view: &Placed| {
            if self.native && view.slot == Slot::SidebarLeft && view.info.name == "inbox.navigation"
            {
                return 0;
            }
            let known = layout::TABS.iter().position(|name| view.info.name == *name);
            known.unwrap_or(layout::TABS.len())
        };
        self.views
            .sort_by(|a, b| (place(a), &a.plugin, &a.id).cmp(&(place(b), &b.plugin, &b.id)));
        cx.notify();
    }

    pub fn slot(&self, slot: Slot) -> Vec<&Placed> {
        self.views
            .iter()
            .chain(&self.panels)
            .filter(|p| p.slot == slot)
            .collect()
    }

    /// The view of a slot that is in front of the others.
    pub fn front(&self, slot: Slot) -> Option<&Placed> {
        let views = self.slot(slot);
        let wanted = self.layout.tabs.get(layout::name(slot));
        let front = views.iter().find(|v| Some(&v.info.name) == wanted);
        front.or(views.first()).copied()
    }

    pub fn set_badge(&mut self, name: String, badge: Badge, cx: &mut Context<Self>) {
        if self.badges.insert(name, badge) != Some(badge) {
            cx.notify();
        }
    }

    /// The window shows the start of a new session.
    pub fn is_new(&self) -> bool {
        self.session.borrow().is_none()
    }

    /// The inbox keeps the selected conversation alive in the background.
    pub fn in_inbox(&self) -> bool {
        self.native
            && self
                .front(Slot::WorkspaceTabs)
                .is_some_and(|v| v.info.name == "inbox")
    }

    fn workspace(&mut self, name: &str) {
        self.reveal_left = false;
        self.layout
            .tabs
            .insert(layout::name(Slot::WorkspaceTabs).into(), name.to_owned());
        self.shared.workspace.send_replace(name.to_owned());
    }

    /// Whether the window has a place for this slot now. The right side is about a
    /// session, so a new one has none.
    pub fn has_place(&self, slot: Slot) -> bool {
        let is_hidden = slot == Slot::SidebarRight && (self.is_new() || self.in_inbox());
        !is_hidden && !self.slot(slot).is_empty()
    }

    /// Opens or closes a side or the panel. One that is not in the window now stays as it
    /// is: nobody would see what happened.
    pub fn toggle(&mut self, slot: Slot, cx: &mut Context<Self>) {
        if !self.has_place(slot) {
            return;
        }
        if self.native && slot == Slot::SidebarLeft && !self.shown[0] {
            self.reveal_left = !self.reveal_left;
            self.reveal_right = false;
            if self.reveal_left {
                self.layout.left.open = true;
            }
            return cx.notify();
        }
        // Dismiss a temporary view without closing the pane on a larger screen.
        if self.reveal_right && matches!(slot, Slot::SidebarLeft | Slot::SidebarRight) {
            self.reveal_right = false;
            if slot == Slot::SidebarRight || self.layout.left.open {
                return cx.notify();
            }
        }
        if slot == Slot::SidebarRight && !self.shown[1] {
            self.reveal_right = true;
        }
        if let Some(pane) = self.layout.pane_mut(slot) {
            pane.open = !pane.open || slot == Slot::SidebarRight && self.reveal_right;
            self.save_layout();
            cx.notify();
        }
    }

    /// Brings the view with this name to the front, and opens what it is in.
    pub fn reveal(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(slot) = self
            .views
            .iter()
            .chain(&self.panels)
            .find(|v| v.info.name == name)
            .map(|v| v.slot)
        else {
            return;
        };
        if slot == Slot::Settings {
            return self.open_settings(Some(name.to_string()), window, cx);
        }
        if self.native && slot == Slot::SidebarRight {
            self.workspace("chat");
        }
        if let Some(pane) = self.layout.pane_mut(slot) {
            pane.open = true;
        }
        self.show_tab(slot, name, cx);
    }

    /// Brings a view of a slot to the front.
    pub fn show_tab(&mut self, slot: Slot, name: &str, cx: &mut Context<Self>) {
        if self.native && slot == Slot::SidebarLeft {
            self.reveal_right = false;
            self.reveal_left = !self.shown[0];
        }
        if slot == Slot::SidebarRight && !self.shown[1] {
            self.reveal_right = true;
        }
        if self.native && slot == Slot::WorkspaceTabs {
            if name == "chat" && self.in_inbox() {
                // Selecting a session again focuses its composer, like clicking
                // the row of the same conversation in the sidebar.
                let current = self.session.borrow().clone();
                self.shared.session.send_replace(current);
            }
            self.workspace(name);
        } else {
            self.layout
                .tabs
                .insert(layout::name(slot).to_string(), name.to_string());
        }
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
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search settings"));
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
        if is_front && !self.in_inbox() && self.session.borrow().as_ref() == Some(&alert.session) {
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

    fn refresh_contributions(&mut self, cx: &mut Context<Self>) {
        self.panels = crate::panel::tabs(&self.contributions, &self.panels, cx);
        self.publish_commands();
        cx.notify();
    }

    pub fn add(&mut self, new: Contribution, cx: &mut Context<Self>) {
        self.contributions.add(new);
        self.refresh_contributions(cx);
    }

    pub fn remove(&mut self, id: &ContributionId, cx: &mut Context<Self>) {
        self.contributions.remove(id);
        self.refresh_contributions(cx);
    }

    pub fn set_feed(&mut self, all: Vec<Contribution>, cx: &mut Context<Self>) {
        self.contributions.set_agent(all);
        self.refresh_contributions(cx);
    }

    /// Runs a command of the list, for a plugin of the window that shows the list too:
    /// the same as a click in the palette does.
    pub fn run_command(&mut self, id: &ContributionId, cx: &mut Context<Self>) {
        let found = self
            .contributions
            .commands()
            .find(|(_, other, _)| *other == id)
            .map(|(side, _, command)| (side, command.action.clone()));
        match found {
            Some((side, action)) => self.invoke(side, id.clone(), action),
            None => tracing::warn!(command = id.0, "this command is not in the list any more"),
        }
        cx.notify();
    }

    pub fn invoke(&self, side: Side, id: ContributionId, mut action: Action) {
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
        } else if typed.key == "escape" && self.reveal_left {
            self.reveal_left = false;
            cx.notify();
        } else {
            return false;
        }
        true
    }

    pub fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = cx.new(|cx| CommandState::new(window, cx));
        state.update(cx, |state, cx| state.focus(window, cx));
        self.palette = Some(state);
        cx.notify();
    }

    pub fn close_palette(&mut self, cx: &mut Context<Self>) {
        self.palette = None;
        cx.notify();
    }
}
