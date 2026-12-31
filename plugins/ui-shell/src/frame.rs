//! What the window draws around the views: the title bar, the tabs, the status bar, the
//! settings and the list of the commands.

use contract_ui::Slot;
use gpui::{
    AnyElement, AnyView, App, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, Pixels, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, relative,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::command::{Command, CommandItem, CommandState};
use gpui_component::kbd::Kbd;
use gpui_component::resizable::{ResizableState, h_resizable, resizable_panel, v_resizable};
use gpui_component::{ActiveTheme as _, TitleBar, h_flex, v_flex};
use ui_native_api::Badge;
use ui_native_api::look::{self, IconName, colors, counts, field, icon, icon_button, u};

use crate::commands;
use crate::layout::{self, MAX, MIN};
use crate::window::{Placed, SettingsOpen, Shell};

/// The groups of the settings pages, in their order. Other groups come after them.
const GROUPS: [&str; 3] = ["This window", "The agent", "Machines"];

/// A switch of the title bar. It opens a side or the panel with one view in front, and
/// closes it again.
struct Switch {
    slot: Slot,
    name: String,
    title: String,
    label: String,
    is_shown: bool,
    badge: Badge,
}

/// Narrow windows keep the controls and put their titles in tooltips.
fn view_icon(name: &str) -> IconName {
    match name {
        "review" => IconName::FileDiff,
        "files" => IconName::Folder,
        "tasks" => IconName::ListChecks,
        "terminal" => IconName::Terminal,
        _ => IconName::PanelRight,
    }
}

impl Shell {
    /// Keep the two workspaces reachable when the sidebar is closed. A return
    /// to the conversation keeps its active turn and draft.
    fn navigation(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.native {
            return None;
        }
        let views = self.slot(Slot::WorkspaceTabs);
        if !views.iter().any(|p| p.info.name == "inbox")
            || !views.iter().any(|p| p.info.name == "chat")
        {
            return None;
        }
        let items = [
            ("inbox", "Show inbox", IconName::Inbox),
            ("chat", "Show conversation", IconName::MessageSquare),
        ];
        let parts = items.into_iter().map(|(name, title, image)| {
            let picked = self
                .front(Slot::WorkspaceTabs)
                .is_some_and(|v| v.info.name == name);
            let badge = self.badges.get(name).copied().unwrap_or_default();
            let count = (badge.count > 0).then(|| {
                div()
                    .text_size(u(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(badge.count.to_string())
            });
            let click = cx.listener(move |shell: &mut Shell, _, _, cx| {
                shell.show_tab(Slot::WorkspaceTabs, name, cx);
            });
            look::segment(name, title, picked, cx)
                .role(Role::Tab)
                .aria_selected(picked)
                .tooltip(title)
                .h(u(26.))
                .px(u(7.))
                .child(h_flex().gap(u(4.)).child(icon(image, 15.)).children(count))
                .on_click(click)
        });
        Some(
            look::segments(cx)
                .id("workspace-switch")
                .role(Role::TabList)
                .aria_label("Workspace")
                .children(parts)
                .into_any_element(),
        )
    }

    fn switches(&self) -> Vec<Switch> {
        let mut all = Vec::new();
        for slot in [Slot::SidebarRight, Slot::PanelBottom] {
            // When the right side fits, its tabs and close button do the same job.
            if slot == Slot::SidebarRight && self.shown[1] {
                continue;
            }
            let is_open = self.layout.pane(slot).is_some_and(|pane| pane.open);
            if !self.has_place(slot) {
                continue;
            }
            let views = self.slot(slot);
            let has_switch = |view: &&Placed| layout::SWITCHES.contains(&view.info.name.as_str());
            let listed = if slot == Slot::PanelBottom && self.is_new() {
                // Before the first session, open a plugin panel directly. Keep
                // the same control for closing whichever tab is in front.
                let selected = if is_open {
                    self.front(slot)
                } else {
                    self.panels.first()
                };
                let Some(panel) = selected else {
                    continue;
                };
                vec![panel]
            } else {
                let mut listed: Vec<_> = views.iter().copied().filter(has_switch).collect();
                if listed.is_empty() {
                    // Without a switch, nobody finds out that there is something.
                    listed.extend(views.first());
                }
                listed
            };
            let front = self.front(slot).map(|view| &view.id);
            for view in listed {
                let is_shown = slot == Slot::PanelBottom && is_open && front == Some(&view.id);
                let (name, title) = (view.info.name.clone(), view.info.title.clone());
                let pane = layout::title(slot);
                let label = match (is_shown, views.len()) {
                    (true, _) => format!("Hide the {pane}"),
                    (false, 1) => format!("Show the {pane}"),
                    (false, _) => format!("Show {title}"),
                };
                all.push(Switch {
                    slot,
                    label,
                    is_shown,
                    badge: self.badges.get(&name).copied().unwrap_or_default(),
                    name,
                    title,
                });
            }
        }
        let place = |switch: &Switch| layout::SWITCHES.iter().position(|n| switch.name == *n);
        all.sort_by_key(|switch| place(switch).unwrap_or(layout::SWITCHES.len()));
        all
    }

    /// The bar at the top of the window. On macOS the buttons of the window are in it.
    fn bar(&self, window: &Window, cx: &App) -> TitleBar {
        let has_buttons = cfg!(target_os = "macos") && !window.is_fullscreen();
        let mut tint = cx.theme().title_bar;
        if cfg!(target_os = "macos") && self.native {
            tint = tint.alpha(0.94);
        }
        TitleBar::new()
            .h(u(44.))
            .min_h(px(40.))
            .pl(px(if has_buttons { 82. } else { 12. }))
            .pr(u(12.))
            .bg(tint)
            .text_size(u(13.))
            .line_height(relative(1.5))
    }

    /// The switch of the left side, the title of the session, and the switches of the
    /// other parts.
    fn title_bar(&self, window: &Window, cx: &mut Context<Self>) -> TitleBar {
        let c = colors(cx);
        let left = Slot::SidebarLeft;
        let side = self.has_place(left).then(|| {
            let visible = if self.native {
                self.shown[0] || self.reveal_left
            } else {
                self.layout.left.open && !self.reveal_right
            };
            let verb = if visible { "Hide" } else { "Show" };
            let name = format!("{verb} the {}", layout::title(left));
            let toggle = cx.listener(move |shell: &mut Self, _, _, cx| shell.toggle(left, cx));
            icon_button("left", icon(IconName::PanelLeft, 16.), name)
                .text_color(c.second)
                .on_click(toggle)
        });
        let of = |at_end: bool| -> Vec<AnyView> {
            let views = self.slot(Slot::Titlebar).into_iter();
            let views = views.filter(|placed| placed.info.at_end == at_end);
            let views = views.filter(|placed| {
                !self.in_inbox()
                    || !matches!(
                        placed.info.name.as_str(),
                        "sessions.title" | "review.branch"
                    )
            });
            views.map(|placed| placed.view.clone()).collect()
        };
        let navigation = self.navigation(cx);
        let compact = window.viewport_size().width < u(780.).to_pixels(cx.theme().font_size);
        let switches = self.switches();
        let switches = (!switches.is_empty()).then(|| {
            let parts = switches.into_iter().map(|switch| {
                let name = switch.name.clone();
                let click = cx.listener(move |shell: &mut Self, _, _, cx| match switch.is_shown {
                    true => shell.toggle(switch.slot, cx),
                    false => {
                        if let Some(pane) = shell.layout.pane_mut(switch.slot) {
                            pane.open = true;
                        }
                        shell.show_tab(switch.slot, &name, cx);
                    }
                });
                let id = SharedString::from(format!("switch-{}", switch.name));
                let button = Button::new(id)
                    .ghost()
                    .h(u(28.))
                    .px(u(7.))
                    .accessibility_label(switch.label.clone());
                let button = match switch.is_shown {
                    true => button.bg(c.tab).text_color(c.accent),
                    false => button.text_color(c.second),
                };
                let shown = h_flex()
                    .gap(u(6.))
                    .text_size(u(12.))
                    .child(icon(view_icon(&switch.name), 15.));
                match compact {
                    true => button.tooltip(switch.label).child(shown),
                    false => button.child(
                        shown
                            .child(switch.title)
                            .children(switch.badge.lines.map(|(new, old)| counts(new, old, cx))),
                    ),
                }
                .on_click(click)
            });
            h_flex().gap(u(3.)).children(parts)
        });
        self.bar(window, cx).child(
            h_flex()
                .size_full()
                .min_w_0()
                .gap(u(10.))
                .children(side)
                .children(navigation)
                .child(h_flex().flex_1().min_w_0().children(of(false)))
                .children(of(true))
                .children(switches),
        )
    }

    /// The tabs of a slot. The right side also has a button that closes it.
    fn tabs(&self, slot: Slot, cx: &mut Context<Self>) -> Option<AnyElement> {
        let views = self.slot(slot);
        if self.native
            && slot == Slot::WorkspaceTabs
            && views.len() == 2
            && views
                .iter()
                .all(|placed| matches!(placed.info.name.as_str(), "chat" | "inbox"))
        {
            return None;
        }
        let can_close = slot == Slot::SidebarRight;
        if views.len() < 2 && !can_close {
            return None;
        }
        let c = colors(cx);
        let front = self.front(slot).map(|view| &view.id);
        let available = self.layout.right.size() / cx.theme().font_size.as_f32();
        let compact = can_close && available < 19.;
        let lines_fit = can_close && available > 25.;
        let tabs = views.iter().map(|view| {
            let is_front = front == Some(&view.id);
            let (name, title) = (view.info.name.clone(), view.info.title.clone());
            let badge = self.badges.get(&name).copied().unwrap_or_default();
            let text = match badge.count {
                0 => title.clone(),
                count => format!("{title} · {count}"),
            };
            let hint = match badge.lines {
                Some((new, old)) => format!("{text}  +{new} −{old}"),
                None => text.clone(),
            };
            let shown = h_flex().gap(u(6.)).text_size(u(12.));
            let shown = match compact {
                true => shown.child(icon(view_icon(&name), 15.)),
                false => shown.child(text).children(
                    badge
                        .lines
                        .filter(|_| lines_fit)
                        .map(|(new, old)| counts(new, old, cx)),
                ),
            };
            let id = SharedString::from(format!("tab-{name}"));
            let show = cx.listener(move |shell: &mut Self, _, _, cx| {
                shell.show_tab(slot, &name, cx);
            });
            let tab = Button::new(id)
                .ghost()
                .role(Role::Tab)
                .aria_selected(is_front)
                .accessibility_label(title)
                .tooltip(hint)
                .h(u(28.))
                .px(u(7.))
                .child(shown);
            let tab = match is_front {
                true => tab
                    .bg(c.tab)
                    .text_color(c.accent)
                    .font_weight(FontWeight::SEMIBOLD),
                false => tab.text_color(c.second),
            };
            tab.on_click(show)
        });
        let close = can_close.then(|| {
            let name = format!("Hide the {}", layout::title(slot));
            let close = cx.listener(move |shell: &mut Self, _, _, cx| shell.toggle(slot, cx));
            icon_button("close-side", icon(IconName::X, 14.), name).on_click(close)
        });
        let bar = h_flex()
            .id(layout::name(slot))
            .role(Role::TabList)
            .w_full()
            .flex_none()
            .h(u(42.))
            .px(u(8.))
            .gap(u(4.))
            .bg(c.panel)
            .children(tabs)
            .child(div().flex_1())
            .children(close);
        Some(bar.into_any_element())
    }

    /// The views of a slot, with tabs.
    fn tabbed(&self, slot: Slot, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let view = self.front(slot).map(|placed| placed.view.clone());
        v_flex()
            .size_full()
            .min_w_0()
            .bg(colors(cx).ground)
            .children(self.tabs(slot, cx))
            .child(div().flex_1().min_h_0().w_full().children(view))
    }

    /// The sides, the conversation and the panel, with borders that the user can drag.
    fn body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let wants = |slot: Slot| {
            let is_open = self.layout.pane(slot).is_some_and(|pane| pane.open);
            is_open && self.has_place(slot)
        };
        let width = window.viewport_size().width.as_f32();
        let sides = (wants(Slot::SidebarLeft), wants(Slot::SidebarRight));
        let bottom = wants(Slot::PanelBottom);
        let (mut left, mut right) = self.layout.sides(width, sides.0, sides.1);
        // An explicit request takes priority until dismissed or until both fit.
        // If even two columns cannot fit, borrow the centre for the requested tab.
        self.reveal_right &= sides.1 && !right;
        let mut centre = Slot::WorkspaceTabs;
        if self.reveal_right {
            (left, right) = self.layout.sides(width, false, true);
            if !right {
                centre = Slot::SidebarRight;
            }
        }
        self.shown = [left, right || self.reveal_right, bottom];
        self.reveal_left &= sides.0 && !left;
        if self.native {
            look::set_sidebar_visible(left, cx);
        }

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
        let c = colors(cx);
        let material = self.native && cfg!(target_os = "macos");
        let side = v_flex().size_full().bg(if material {
            c.panel.alpha(0.94)
        } else {
            c.panel
        });
        let overlay = self.reveal_left.then(|| {
            let close = cx.listener(|shell: &mut Shell, _, _, cx| {
                shell.reveal_left = false;
                cx.notify();
            });
            let panel = v_flex()
                .h_full()
                .w(px(self.layout.left.size().min(width * 0.8)))
                .bg(c.panel)
                .shadow_lg()
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .children(left_views.iter().cloned());
            div()
                .id("compact-sidebar")
                .absolute()
                .inset_0()
                .occlude()
                .bg(cx.theme().overlay)
                .on_mouse_down(MouseButton::Left, close)
                .child(panel)
        });
        let columns = h_resizable("columns")
            .with_state(&self.columns)
            .child(
                resizable_panel()
                    .size(px(self.layout.left.size()))
                    .size_range(limits.clone())
                    .fixed()
                    .visible(left)
                    .child(side.children(left_views)),
            )
            .child(resizable_panel().child(self.tabbed(centre, cx)))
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
                if let (true, Some(size)) = (shell.shown[1] && !shell.reveal_right, sizes.get(2)) {
                    shell.layout.right.size = size.as_f32();
                }
            }));
        let rows = v_resizable("rows")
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
            }));
        div().size_full().relative().child(rows).children(overlay)
    }

    /// The state of the session on the left. On the right: the items of the plugins, what
    /// the session used, and the way to the commands.
    fn status_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let c = colors(cx);
        let of = |at_end: bool| -> Vec<AnyView> {
            let views = self.slot(Slot::Statusbar).into_iter();
            let views = views.filter(|placed| placed.info.at_end == at_end);
            views.map(|placed| placed.view.clone()).collect()
        };
        let small = |button: Button| button.ghost().h(u(20.)).px(u(4.)).mx(u(-4.));
        let mut items = Vec::new();
        for (at, (side, id, item)) in self.contributions.status_items().enumerate() {
            let text: SharedString = item.text.clone().into();
            let shown = div().text_size(u(12.)).child(text.clone());
            items.push(match item.action.clone() {
                None => {
                    let line = div().id(("status", at)).role(Role::Status);
                    line.aria_label(text).child(shown).into_any_element()
                }
                Some(action) => {
                    let id = id.clone();
                    let click = cx.listener(move |shell: &mut Self, _, _, _| {
                        shell.invoke(side, id.clone(), action.clone());
                    });
                    small(Button::new(("status", at)))
                        .text_color(c.second)
                        .accessibility_label(text)
                        .child(shown)
                        .on_click(click)
                        .into_any_element()
                }
            });
        }
        let open = cx.listener(|shell: &mut Self, _, window, cx| shell.open_palette(window, cx));
        let keys = commands::keys(commands::COMMANDS).map(|keys| Kbd::format(&keys));
        let commands = match window.viewport_size().width < u(720.).to_pixels(cx.theme().font_size)
        {
            true => icon_button("open-commands", icon(IconName::Command, 14.), "Commands"),
            false => small(Button::new("open-commands"))
                .accessibility_label("Commands")
                .child(
                    h_flex()
                        .gap(u(6.))
                        .text_size(u(12.))
                        .child("Commands")
                        .children(keys),
                ),
        };
        let commands = commands.text_color(c.second).on_click(open);
        h_flex()
            .w_full()
            .flex_none()
            .min_h(u(28.))
            .px(u(14.))
            .gap(u(12.))
            .bg(c.panel)
            .text_size(u(12.))
            .text_color(c.muted)
            .child(h_flex().flex_1().min_w_0().gap(u(12.)).children(of(false)))
            .children(items)
            .children(of(true))
            .child(commands)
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

    /// The settings: the list of the pages, and the page in front. They cover everything
    /// else.
    fn settings(&self, open: &SettingsOpen, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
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

        let small = |text: String| div().text_size(u(11.)).text_color(c.muted).child(text);
        let mut groups = Vec::new();
        let mut list = v_flex().gap(u(1.));
        let mut group = None;
        for (at, page) in listed.iter().enumerate() {
            if page.info.group != group {
                group = page.info.group.clone();
                if at > 0 {
                    groups.push(std::mem::replace(&mut list, v_flex().gap(u(1.))));
                }
                let heading = |group| small(group).px(u(10.)).pb(u(4.));
                let heading = group.clone().map(heading);
                list = list.children(heading.map(|h| h.font_weight(FontWeight::SEMIBOLD)));
            }
            let (name, title) = (page.info.name.clone(), page.info.title.clone());
            let count = self.badges.get(&name).map_or(0, |badge| badge.count);
            let show = cx.listener(move |shell: &mut Self, _, _, cx| {
                if let Some(open) = &mut shell.settings {
                    open.page = Some(name.clone());
                }
                shell.recording = None;
                cx.notify();
            });
            let is_front = front.is_some_and(|front| front.id == page.id);
            let weight = match is_front {
                true => FontWeight::SEMIBOLD,
                false => FontWeight::NORMAL,
            };
            let shown = h_flex()
                .w_full()
                .text_size(u(13.))
                .font_weight(weight)
                .child(div().flex_1().min_w_0().truncate().child(title.clone()))
                .children((count > 0).then(|| small(count.to_string())));
            let row = look::row(("page", at), title, is_front, shown);
            list = list.child(row.px(u(10.)).on_click(show));
        }
        groups.push(list);
        let nothing = listed.is_empty().then(|| {
            let text = "No page has this in its title.";
            let line = div().id("no-page").role(Role::Status).aria_label(text);
            line.px(u(10.)).text_color(c.muted).child(text)
        });

        let close = cx.listener(|shell: &mut Self, _, _, cx| shell.close_settings(cx));
        let back = h_flex()
            .gap(u(6.))
            .text_size(u(13.))
            .child(icon(IconName::ChevronLeft, 14.))
            .child("Back to sessions");
        let back = Button::new("close-settings")
            .ghost()
            .h(u(28.))
            .px(u(8.))
            .text_color(c.second)
            .accessibility_label("Close the settings")
            .child(back)
            .on_click(close);
        let search = field(&open.search, 28.)
            .prefix(icon(IconName::Search, 14.).text_color(c.muted))
            .aria_label("Search the settings");
        let bar = self.bar(window, cx).child(
            h_flex()
                .size_full()
                .min_w_0()
                .gap(u(10.))
                .child(back)
                .child(div().font_weight(FontWeight::SEMIBOLD).child("Settings"))
                .child(div().flex_1())
                .child(
                    div()
                        .w(u(240.))
                        .flex_none()
                        // A press in the field must not move the window.
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(search),
                ),
        );
        let nav = v_flex()
            .id("settings-list")
            .w(u(240.))
            .flex_none()
            .h_full()
            .overflow_y_scroll()
            .gap(u(16.))
            .px(u(8.))
            .py(u(16.))
            .bg(c.panel)
            .border_r_1()
            .border_color(c.line)
            .children(groups)
            .children(nothing)
            .child(div().flex_1())
            .child(
                div()
                    .px(u(10.))
                    .text_size(u(12.))
                    .text_color(c.second)
                    .child("Open Profile to review plugins and providers."),
            );
        v_flex()
            .id("settings")
            .role(Role::Group)
            .aria_label("Settings")
            .size_full()
            .child(bar)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_start()
                    .child(nav)
                    .child(
                        div()
                            .id("settings-page")
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .overflow_y_scroll()
                            .children(front.map(|page| page.view.clone())),
                    ),
            )
            .into_any_element()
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
            .bordered(false)
            .rounded(u(9.))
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
            .pt(u(96.))
            .bg(cx.theme().overlay)
            .on_any_mouse_down(close)
            .child(
                div()
                    .id("commands-list")
                    .occlude()
                    .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
                    .w(u(560.))
                    .rounded(u(10.))
                    .border_1()
                    .border_color(colors(cx).edge)
                    .shadow_lg()
                    .bg(cx.theme().popover)
                    .child(list),
            )
            .into_any_element()
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette.clone();
        let palette = palette.map(|state| self.palette(&state, cx));
        let content = match &self.settings {
            Some(open) => self.settings(open, window, cx),
            None => {
                // The title bar needs the panes which actually fit in this frame.
                let body = self.body(window, cx);
                v_flex()
                    .size_full()
                    .child(self.title_bar(window, cx))
                    .child(div().flex_1().min_h_0().w_full().child(body))
                    .child(self.status_bar(window, cx))
                    .into_any_element()
            }
        };
        let c = colors(cx);
        div()
            .size_full()
            .relative()
            .bg(
                if cfg!(target_os = "macos") && self.native && self.settings.is_none() {
                    c.ground.alpha(0.)
                } else {
                    c.ground
                },
            )
            .text_color(c.text)
            .text_size(u(13.))
            .line_height(relative(1.5))
            .child(content)
            .children(palette)
    }
}
