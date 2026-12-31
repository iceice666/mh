//! The settings pages of the window itself.

use std::sync::Arc;

use contract_ui::{Prefs, ThemeChoice, WhileBusy};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Role, StatefulInteractiveElement as _, Styled as _, Subscription,
    Task, Window, div,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::kbd::Kbd;
use gpui_component::switch::Switch;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, h_flex, v_flex,
};
use ui_native_api::look::{
    self, IconName, button, colors, field, icon, icon_button, segment, segments, settings, u,
};
use ui_native_api::{ViewFactory, ViewInfo};

use crate::{Shared, commands, window};

/// The smallest and the largest size of the text that the buttons give, in pixels.
const TEXT_SIZES: (f32, f32) = (11.0, 24.0);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    General,
    Appearance,
    Shortcuts,
    Notifications,
}

pub fn pages(shared: &Arc<Shared>) -> Vec<(ViewInfo, ViewFactory)> {
    let page = |name: &str, title: &str, kind: Kind| {
        let shared = shared.clone();
        let info = ViewInfo::new(name, title).in_group("This window");
        let view = ViewFactory::new(move |window, cx| Page::new(shared, kind, window, cx));
        (info, view)
    };
    vec![
        page("settings.general", "General", Kind::General),
        page("settings.appearance", "Appearance", Kind::Appearance),
        page("settings.shortcuts", "Keyboard shortcuts", Kind::Shortcuts),
        page(
            "settings.notifications",
            "Notifications",
            Kind::Notifications,
        ),
    ]
}

struct Page {
    shared: Arc<Shared>,
    kind: Kind,
    prefs: Prefs,
    /// Filters the commands of the shortcuts page.
    search: Entity<InputState>,
    _watch: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl Page {
    fn new(shared: Arc<Shared>, kind: Kind, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut changes = shared.prefs.subscribe();
        let watch = cx.spawn(async move |page, cx| {
            loop {
                let prefs = changes.borrow_and_update().clone();
                let shown = page.update(cx, |page: &mut Self, cx| {
                    page.prefs = prefs;
                    cx.notify();
                });
                if shown.is_err() || changes.changed().await.is_err() {
                    return;
                }
            }
        });
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search the commands"));
        let mut subscriptions = vec![cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })];
        // The commands come and go with their plugins.
        if let Some(shell) = window::shell(cx).and_then(|shell| shell.upgrade()) {
            subscriptions.push(cx.observe(&shell, |_, _, cx| cx.notify()));
        }
        let prefs = shared.prefs.borrow().clone();
        Self {
            prefs,
            shared,
            kind,
            search,
            _watch: watch,
            _subscriptions: subscriptions,
        }
    }

    fn change(&self, change: impl FnOnce(&mut Prefs)) {
        let mut prefs = self.shared.prefs.borrow().clone();
        change(&mut prefs);
        self.shared.set_prefs(prefs);
    }

    /// A switch for one yes or no.
    fn switch(
        &self,
        id: &'static str,
        label: &str,
        is_on: bool,
        set: fn(&mut Prefs, bool),
        cx: &mut Context<Self>,
    ) -> Switch {
        let this = cx.weak_entity();
        Switch::new(id)
            .small()
            .checked(is_on)
            .accessibility_label(label.to_string())
            .on_click(move |on, _, cx| {
                let on = *on;
                let _ = this.update(cx, |page, _| page.change(|prefs| set(prefs, on)));
            })
    }

    /// A switch with several parts, of which one is chosen.
    fn choice<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        options: &[(&'static str, T)],
        current: T,
        set: fn(&mut Prefs, T),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let buttons = options.iter().enumerate().map(|(at, (label, value))| {
            let value = *value;
            let choose = cx.listener(move |page: &mut Self, _, _, _| {
                page.change(|prefs| set(prefs, value));
            });
            let part = segment((id, at), *label, value == current, cx).px(u(10.));
            part.child(div().text_size(u(12.)).child(*label))
                .on_click(choose)
        });
        let buttons: Vec<_> = buttons.collect();
        segments(cx).children(buttons).into_any_element()
    }

    fn general(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let general = &self.prefs.general;
        let restore = self.switch(
            "restore",
            "Open the last session at the start",
            general.restore_session,
            |prefs, on| prefs.general.restore_session = on,
            cx,
        );
        let enter = self.choice(
            "enter",
            &[("Queue", WhileBusy::Queue), ("Steer", WhileBusy::Steer)],
            general.enter_while_busy,
            |prefs, value| prefs.general.enter_while_busy = value,
            cx,
        );
        vec![
            line(
                "Open the last session at the start",
                "Otherwise the window starts with a new session.",
                restore,
                cx,
            ),
            line(
                "Enter while a turn runs",
                "Queue waits for the end of the turn. Steer puts the message into the turn, \
                 before the next call of the model. The other one is on Cmd or Ctrl with Enter.",
                enter,
                cx,
            ),
        ]
    }

    fn appearance(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let appearance = &self.prefs.appearance;
        let themes = [
            ("System", ThemeChoice::System),
            ("Light", ThemeChoice::Light),
            ("Dark", ThemeChoice::Dark),
        ];
        let theme = self.choice(
            "theme",
            &themes,
            appearance.theme,
            |prefs, value| prefs.appearance.theme = value,
            cx,
        );
        let now = cx.theme().font_size.as_f32();
        let step = |by: f32| {
            cx.listener(move |page: &mut Self, _, _, _| {
                let size = (now + by).clamp(TEXT_SIZES.0, TEXT_SIZES.1);
                page.change(|prefs| prefs.appearance.font_size = Some(size));
            })
        };
        let reset = cx.listener(|page: &mut Self, _, _, _| {
            page.change(|prefs| prefs.appearance.font_size = None);
        });
        let size = div()
            .id("text-size")
            .role(Role::Status)
            .aria_label(format!("Text size {now}"))
            .w(u(48.))
            .text_center()
            .child(format!("{now} px"));
        let by = |id: &'static str, name: IconName, tooltip: &'static str| {
            Button::new(id)
                .size(u(28.))
                .p_0()
                .tooltip(tooltip)
                .child(icon(name, 13.))
        };
        let sizes = h_flex()
            .gap(u(4.))
            .child(
                button("default-size", "Default")
                    .ghost()
                    .disabled(appearance.font_size.is_none())
                    .on_click(reset),
            )
            .child(by("smaller", IconName::Minus, "Smaller").on_click(step(-1.0)))
            .child(size)
            .child(by("larger", IconName::Plus, "Larger").on_click(step(1.0)));
        vec![
            line(
                "Theme",
                "System follows the appearance of the system.",
                theme,
                cx,
            ),
            line(
                "Text size",
                "The size of the text in the whole window.",
                sizes,
                cx,
            ),
        ]
    }

    fn notifications(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let about = "A notification of the system, when the window is not in front.";
        let wanted = &self.prefs.notifications;
        let mut rows = Vec::new();
        let mut add = |id, label: &'static str, is_on, set: fn(&mut Prefs, bool)| {
            let switch = self.switch(id, label, is_on, set, cx);
            rows.push(line(label, about, switch, cx));
        };
        let needs_you = "A session waits for your answer";
        add("needs-you", needs_you, wanted.needs_you, |prefs, on| {
            prefs.notifications.needs_you = on;
        });
        add("done", "A turn is done", wanted.done, |prefs, on| {
            prefs.notifications.done = on;
        });
        add("failed", "A turn failed", wanted.failed, |prefs, on| {
            prefs.notifications.failed = on;
        });
        let send = cx.listener(|page: &mut Self, _, window, cx| page.try_out(window, cx));
        let about = "Sends one now. When nothing shows, allow mh in the notification settings \
                     of the system, and turn off its focus mode.";
        let button = button("try-out", "Send a test").on_click(send);
        rows.push(line("Try it out", about, button, cx));
        rows
    }

    /// Sends a notification the way a session does, also while the window is in front.
    fn try_out(&self, window: &mut Window, cx: &mut Context<Self>) {
        let ui = self.shared.ui.clone();
        let clicked = Box::new(move || {
            ui.send(|cx| {
                window::to_front(cx);
                window::update(cx, |_, window, cx| {
                    let text = "The click on the test came back to mh.".to_string();
                    window::notify(text, false, window, cx);
                });
            });
        });
        let body = "Click it to come back to mh.";
        let shown = self.shared.notifier.show("A test of mh", body, clicked);
        if let Err(error) = shown {
            let text = format!("The system shows no notifications of mh: {error}");
            window::notify(text, true, window, cx);
        }
    }

    /// Every command with a name, and the keys for it.
    fn shortcuts(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let c = colors(cx);
        let query = self.search.read(cx).value().trim().to_lowercase();
        let Some(shell) = window::shell(cx).and_then(|shell| shell.upgrade()) else {
            return Vec::new();
        };
        struct Line {
            name: String,
            title: String,
            keys: Option<gpui::Keystroke>,
            /// Another command has the keys that this one wants.
            taken_by: Option<String>,
            is_chosen: bool,
        }
        let (lines, recording) = {
            let shell = shell.read(cx);
            let all = &shell.contributions;
            let mut lines = Vec::new();
            for (_, id, command) in all.commands() {
                let Some(name) = command.name.clone() else {
                    continue;
                };
                if !command.title.to_lowercase().contains(&query) {
                    continue;
                }
                let keys = all.keys_of(command);
                let owner = keys.as_ref().filter(|_| !all.has_keys(id));
                let owner = owner.and_then(|keys| all.owner_of(keys));
                lines.push(Line {
                    is_chosen: self.prefs.shortcuts.contains_key(&name),
                    name,
                    title: command.title.clone(),
                    taken_by: owner.map(|owner| owner.title.clone()),
                    keys,
                });
            }
            (lines, shell.recording.clone())
        };
        let mut rows = Vec::new();
        for (at, line) in lines.into_iter().enumerate() {
            let is_recording = recording.as_ref() == Some(&line.name);
            let record = {
                let (shell, name) = (shell.downgrade(), line.name.clone());
                move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| {
                    let name = name.clone();
                    let _ = shell.update(cx, |shell, cx| {
                        shell.recording = Some(name);
                        cx.notify();
                    });
                }
            };
            let set = |keys: Option<&'static str>| {
                let name = line.name.clone();
                cx.listener(move |page: &mut Self, _, _, _| {
                    page.change(|prefs| match keys {
                        Some(keys) => drop(prefs.shortcuts.insert(name.clone(), keys.to_string())),
                        None => drop(prefs.shortcuts.remove(&name)),
                    });
                })
            };
            let label = match (&line.keys, is_recording) {
                (_, true) => "press the keys".to_string(),
                (Some(keys), false) => commands::text(keys),
                (None, false) => "no shortcut".to_string(),
            };
            let shown = div()
                .id(("keys", at))
                .role(Role::Status)
                .aria_label(format!("{}: {label}", line.title));
            let shown = match (line.keys.clone(), is_recording) {
                (Some(keys), false) => shown.child(Kbd::new(keys)),
                _ => shown.text_size(u(12.)).text_color(c.muted).child(label),
            };
            let change = button(("change", at), "Change").selected(is_recording);
            let change =
                change.accessibility_label(format!("Change the shortcut of {}", line.title));
            let remove = icon_button(
                ("remove", at),
                icon(IconName::X, 13.),
                format!("Remove the shortcut of {}", line.title),
            );
            let reset = line.is_chosen.then(|| {
                let name = format!("Reset the shortcut of {}", line.title);
                let reset = icon_button(("reset", at), icon(IconName::Undo2, 13.), name);
                reset.on_click(set(None))
            });
            // Without keys there is nothing to remove.
            let remove = line.keys.is_some().then(|| remove.on_click(set(Some(""))));
            let controls = h_flex()
                .flex_none()
                .gap(u(4.))
                .child(shown.mr(u(8.)))
                .children(reset)
                .children(remove)
                .child(change.on_click(record));
            let conflict = line.taken_by.map(|other| {
                let text = format!("These keys already belong to \u{201c}{other}\u{201d}.");
                let line = div().id(("conflict", at)).role(Role::Alert);
                line.aria_label(text.clone())
                    .text_size(u(12.))
                    .text_color(c.red)
                    .child(text)
            });
            rows.push(
                h_flex()
                    .w_full()
                    .min_h(u(46.))
                    .px(u(16.))
                    .py(u(6.))
                    .gap(u(16.))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().child(line.title))
                            .children(conflict),
                    )
                    .child(controls)
                    .into_any_element(),
            );
        }
        rows
    }
}

/// One setting of a page.
fn line(
    title: &'static str,
    about: &'static str,
    control: impl IntoElement,
    cx: &Context<Page>,
) -> AnyElement {
    look::settings::row(title, about, control, cx).into_any_element()
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, about, rows) = match self.kind {
            Kind::General => ("General", "", self.general(cx)),
            Kind::Appearance => ("Appearance", "", self.appearance(cx)),
            Kind::Shortcuts => (
                "Keyboard shortcuts",
                "The keys that you choose win over the keys that a command comes with.",
                self.shortcuts(cx),
            ),
            Kind::Notifications => (
                "Notifications",
                "They say what happened, and nothing of the conversation: a locked screen can \
                 show them.",
                self.notifications(cx),
            ),
        };
        let search = (self.kind == Kind::Shortcuts).then(|| {
            field(&self.search, 30.)
                .prefix(icon(IconName::Search, 14.).text_color(colors(cx).muted))
                .aria_label("Search the commands")
        });
        let nothing = rows.is_empty();
        let nothing = nothing.then(|| settings::empty_row("No command has this in its title.", cx));
        settings::page(title, about, "", cx)
            .children(search)
            .child(settings::rows(rows.into_iter().chain(nothing), cx))
    }
}
