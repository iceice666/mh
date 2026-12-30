use contract_session::SessionId;
use contract_ui::{Action, Contribution, ContributionId, Slot};
use gpui::{
    AnyElement, AnyView, AnyWindowHandle, App, AppContext as _, Bounds, Context, Entity, Global,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Role,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, TitlebarOptions, WeakEntity,
    Window, WindowBounds, WindowOptions, div, prelude::FluentBuilder as _, px, size,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::command::{Command, CommandItem, CommandState};
use gpui_component::kbd::Kbd;
use gpui_component::notification::Notification;
use gpui_component::status_bar::StatusBar;
use gpui_component::{
    ActiveTheme as _, Root, Selectable as _, Sizable as _, Theme, WindowExt as _, h_flex, v_flex,
};
use tokio::sync::{mpsc, oneshot, watch};

use crate::Invoked;
use crate::commands::{self, Contributions, Side};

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
    session: watch::Receiver<Option<SessionId>>,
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
        window
            .observe_window_appearance(|window, cx| {
                Theme::sync_system_appearance(Some(window), cx);
            })
            .detach();
        Theme::sync_system_appearance(Some(window), cx);
        let shell = cx.new(|cx| Shell::new(invoke, session, closed, cx));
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

pub fn notify(text: String, is_error: bool, window: &mut Window, cx: &mut App) {
    let note = match is_error {
        true => Notification::error(text),
        false => Notification::info(text),
    };
    // An error stays until the user has seen it.
    window.push_notification(note.autohide(!is_error), cx);
}

struct Placed {
    slot: Slot,
    plugin: String,
    id: ContributionId,
    view: AnyView,
}

/// The content of the window.
pub struct Shell {
    /// Sorted by the plugin.
    views: Vec<Placed>,
    contributions: Contributions,
    /// The view in front in the slot `WorkspaceTabs`.
    tab: Option<ContributionId>,
    palette: Option<Entity<CommandState>>,
    session: watch::Receiver<Option<SessionId>>,
    invoke: mpsc::UnboundedSender<Invoked>,
    closed: mpsc::UnboundedSender<()>,
    _keys: Subscription,
}

impl Shell {
    fn new(
        invoke: mpsc::UnboundedSender<Invoked>,
        session: watch::Receiver<Option<SessionId>>,
        closed: mpsc::UnboundedSender<()>,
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
        Self {
            views: Vec::new(),
            contributions: Contributions::default(),
            tab: None,
            palette: None,
            session,
            invoke,
            closed,
            _keys: keys,
        }
    }

    pub fn add_view(
        &mut self,
        id: ContributionId,
        plugin: String,
        slot: Slot,
        view: AnyView,
        cx: &mut Context<Self>,
    ) {
        self.views.push(Placed {
            slot,
            plugin,
            id,
            view,
        });
        self.views
            .sort_by(|a, b| (&a.plugin, &a.id).cmp(&(&b.plugin, &b.id)));
        cx.notify();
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
        if commands::is(typed, commands::COMMANDS) {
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
            let keys = command.shortcut.as_deref().and_then(commands::keys);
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

    fn workspace(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = self.slot(Slot::WorkspaceTabs);
        let front = tabs
            .iter()
            .position(|tab| Some(&tab.id) == self.tab.as_ref());
        let front = front.unwrap_or(0);
        let bar = (tabs.len() > 1).then(|| {
            let tabs = tabs.iter().enumerate().map(|(i, tab)| {
                let id = tab.id.clone();
                Button::new(("tab", i))
                    .label(tab.plugin.clone())
                    .ghost()
                    .small()
                    .selected(i == front)
                    .on_click(cx.listener(move |shell: &mut Self, _, _, cx| {
                        shell.tab = Some(id.clone());
                        cx.notify();
                    }))
            });
            h_flex().p_1().gap_1().children(tabs)
        });
        let view = tabs.get(front).map(|tab| tab.view.clone());
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .children(bar)
            .child(div().flex_1().min_h_0().children(view))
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().border;
        let views = |slot| -> Vec<AnyView> {
            let views = self.slot(slot).into_iter();
            views.map(|placed| placed.view.clone()).collect()
        };
        let part = |slot| Some(views(slot)).filter(|views| !views.is_empty());
        let side = |views| v_flex().w(px(260.)).flex_none().h_full().children(views);
        let left = part(Slot::SidebarLeft).map(|views| side(views).border_r_1());
        let right = part(Slot::SidebarRight).map(|views| side(views).border_l_1());
        let top = part(Slot::Titlebar).map(|views| h_flex().w_full().border_b_1().children(views));
        let bottom = part(Slot::PanelBottom).map(|views| {
            v_flex()
                .h(px(240.))
                .flex_none()
                .border_t_1()
                .children(views)
        });
        let palette = self.palette.clone();
        let palette = palette.map(|state| self.palette(&state, cx));
        v_flex()
            .size_full()
            .relative()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .when_some(top, |all, top| all.child(top.border_color(border)))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .children(left.map(|side| side.border_color(border)))
                    .child(self.workspace(cx))
                    .children(right.map(|side| side.border_color(border))),
            )
            .children(bottom.map(|panel| panel.border_color(border)))
            .child(self.status_bar(cx))
            .children(palette)
    }
}
