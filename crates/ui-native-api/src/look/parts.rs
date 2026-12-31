use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use contract_ui::Prefs;
use gpui::{
    App, Context, Div, ElementId, Entity, FontWeight, Hsla, IntoElement, Keystroke,
    OperatingSystem, ParentElement as _, RenderOnce, SharedString, Styled, Task, Window, div,
    percentage, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::kbd::Kbd;
use gpui_component::{Icon, Selectable as _, Sizable as _, h_flex, v_flex};

use super::{IconName, colors, u};

/// An icon, `size` pixels wide. It has the colour of the text around it.
pub fn icon(name: IconName, size: f32) -> Icon {
    Icon::new(name).size(u(size)).flex_none()
}

/// A button that is only an [`icon`]. The tooltip is also its name for a screen reader.
pub fn icon_button(
    id: impl Into<ElementId>,
    icon: Icon,
    tooltip: impl Into<SharedString>,
) -> Button {
    Button::new(id)
        .ghost()
        .size(u(28.))
        .p_0()
        .tooltip(tooltip)
        .child(icon)
}

/// A button with a text and a border. `primary()` uses the accent, and `ghost()` takes
/// the border away.
pub fn button(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Button {
    Button::new(id).label(text).small().h(u(28.)).px(u(10.))
}

/// Like [`button`], but smaller, for a line with many of them.
pub fn small_button(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Button {
    let text = text.into();
    Button::new(id)
        .h(u(26.))
        .px(u(10.))
        .accessibility_label(text.clone())
        .child(div().text_size(u(12.)).child(text))
}

/// A text field with one line and a border, `height` pixels high.
pub fn field(text: &Entity<InputState>, height: f32) -> Input {
    let input = Input::new(text).small().px(u(10.)).gap(u(8.));
    // The other `h` of an input is only for one with several lines.
    Styled::h(input, u(height))
}

/// A row of a list, as wide as its place. `content` fills it, and `label` is for a
/// screen reader.
pub fn row(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    is_picked: bool,
    content: impl IntoElement,
) -> Button {
    Button::new(id)
        .ghost()
        .w_full()
        .min_w_0()
        .h(u(30.))
        .px(u(8.))
        .selected(is_picked)
        .accessibility_label(label)
        .child(h_flex().size_full().min_w_0().child(content))
}

/// The track of a switch with several parts. Its children are made with [`segment`].
pub fn segments(cx: &App) -> Div {
    h_flex()
        .flex_none()
        .p(u(2.))
        .gap(u(2.))
        .rounded(u(7.))
        .bg(colors(cx).track)
}

/// One part of [`segments`]. The label is for a screen reader: the caller adds what the
/// part shows.
pub fn segment(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    is_chosen: bool,
    cx: &App,
) -> Button {
    let c = colors(cx);
    let button = Button::new(id)
        .ghost()
        .rounded(px(5.))
        .h(u(24.))
        .px(u(8.))
        .selected(is_chosen)
        .accessibility_label(label);
    match is_chosen {
        true => button
            .bg(c.knob)
            .text_color(c.accent)
            .font_weight(FontWeight::MEDIUM),
        false => button.text_color(c.second),
    }
}

/// One of several filters.
pub fn pill(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    text: impl Into<SharedString>,
    is_chosen: bool,
    cx: &App,
) -> Button {
    let c = colors(cx);
    let button = Button::new(id)
        .rounded(px(999.))
        .h(u(24.))
        .px(u(8.))
        .selected(is_chosen)
        .accessibility_label(label)
        .child(div().text_size(u(12.)).child(text.into()));
    match is_chosen {
        true => button
            .bg(c.text)
            .border_color(c.text)
            .text_color(c.ground)
            .font_weight(FontWeight::MEDIUM),
        false => button.border_color(c.edge).text_color(c.soft),
    }
}

/// How many lines were added and removed: `+86 −12`.
pub fn counts(added: usize, removed: usize, cx: &App) -> Div {
    let c = colors(cx);
    h_flex()
        .flex_none()
        .gap(u(5.))
        .child(div().text_color(c.green).child(format!("+{added}")))
        .child(div().text_color(c.red).child(format!("\u{2212}{removed}")))
}

/// A filled circle that says the state of something.
pub fn dot(size: f32, color: Hsla) -> Div {
    div().flex_none().size(u(size)).rounded_full().bg(color)
}

/// The box in front of something that the user can choose together with others.
pub fn tick(is_on: bool, cx: &App) -> Div {
    let c = colors(cx);
    let place = h_flex()
        .flex_none()
        .size(u(13.))
        .justify_center()
        .rounded(u(3.))
        .border_1();
    match is_on {
        true => place
            .border_color(c.accent)
            .bg(c.accent)
            .child(icon(IconName::Check, 10.).text_color(c.ground)),
        false => place.border_color(c.muted).bg(c.ground),
    }
}

/// The circle in front of something that the user can choose instead of the others.
pub fn radio(is_on: bool, cx: &App) -> Div {
    let c = colors(cx);
    let place = h_flex()
        .flex_none()
        .size(u(13.))
        .justify_center()
        .rounded_full()
        .border_1()
        .bg(c.ground);
    match is_on {
        true => place.border_color(c.accent).child(dot(7., c.accent)),
        false => place.border_color(c.muted),
    }
}

/// A box with a border. The background of a child is not cut at its round corners, so a
/// child at the top or the bottom with a background needs them too: see [`card_head`].
pub fn card(cx: &App) -> Div {
    v_flex()
        .w_full()
        .min_w_0()
        .border_1()
        .border_color(colors(cx).line)
        .rounded(u(8.))
}

/// The first line of a [`card`]. When something is below it, it has a background and a
/// border.
pub fn card_head(is_open: bool, cx: &App) -> Div {
    let c = colors(cx);
    let head = h_flex()
        .w_full()
        .min_w_0()
        .min_h(u(34.))
        .px(u(12.))
        .gap(u(8.));
    match is_open {
        true => head
            .bg(c.panel)
            .border_b_1()
            .border_color(c.line)
            .rounded_t(u(7.)),
        false => head,
    }
}

/// A line in the middle of an empty view.
pub fn notice(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .w_full()
        .p(u(16.))
        .text_size(u(13.))
        .text_color(colors(cx).muted)
        .child(text.into())
}

/// A ring that turns while something runs.
///
/// It has its own slow clock. An animation of gpui draws the whole window in every frame
/// of the display, and a turn of the agent can take an hour. All rings turn at the same
/// moments, so that many of them need no more frames than one.
#[derive(IntoElement)]
pub struct Busy {
    id: ElementId,
    size: f32,
    color: Option<Hsla>,
}

/// The steps of one turn, and the milliseconds of each.
const STEPS: u64 = 12;
const STEP: u64 = 90;

/// The milliseconds since the first ring turned.
fn beat() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

impl Busy {
    /// `size` is in pixels.
    pub fn new(id: impl Into<ElementId>, size: f32) -> Self {
        Self {
            id: id.into(),
            size,
            color: None,
        }
    }

    /// Another colour than blue.
    pub fn color(mut self, color: Hsla) -> Self {
        self.color = Some(color);
        self
    }
}

struct Turning {
    /// Ends when the ring is not drawn any more. The user can want no movement: then
    /// there is none.
    clock: Option<Task<()>>,
}

impl Turning {
    fn new(cx: &mut Context<Self>) -> Self {
        let clock = async move |ring: gpui::WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
            loop {
                let wait = Duration::from_millis(STEP - beat() % STEP);
                cx.background_executor().timer(wait).await;
                if ring.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        };
        let is_still = cx.reduce_motion();
        Self {
            clock: (!is_still).then(|| cx.spawn(clock)),
        }
    }
}

impl RenderOnce for Busy {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let ring = window.use_keyed_state(self.id, cx, |_, cx| Turning::new(cx));
        let step = match ring.read(cx).clock {
            Some(_) => beat() / STEP % STEPS,
            None => 0,
        };
        icon(IconName::LoaderCircle, self.size)
            .text_color(self.color.unwrap_or(colors(cx).blue))
            .rotate(percentage(step as f32 / STEPS as f32))
    }
}

/// The keys of a shortcut like `secondary-shift-l`. `secondary` is Command on macOS and
/// Ctrl elsewhere.
pub fn keys(shortcut: &str) -> Option<Keystroke> {
    let os = match cfg!(target_os = "macos") {
        true => OperatingSystem::Mac,
        false => OperatingSystem::Linux,
    };
    Keystroke::parse_with_os(shortcut, os).ok()
}

/// The shortcut of a command, as a button shows it: `⌘N`. The user can have chosen
/// other keys than `own`, or none.
pub fn shortcut(prefs: &Prefs, command: &str, own: &str) -> Option<SharedString> {
    let chosen = prefs.shortcuts.get(command).map(String::as_str);
    // An empty text takes the shortcut away.
    let text = Some(chosen.unwrap_or(own)).filter(|text| !text.is_empty())?;
    Some(Kbd::format(&keys(text)?).into())
}

/// A path like a person writes it: `~/code/mh`.
pub fn short_path(path: &Path, home: Option<&Path>) -> String {
    let inside = home.and_then(|home| path.strip_prefix(home).ok());
    match inside {
        None => path.display().to_string(),
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_in_the_home_directory_is_short() {
        let home = Path::new("/home/me");
        let short = |path: &str| short_path(Path::new(path), Some(home));
        assert_eq!(short("/home/me/code/mh"), "~/code/mh");
        assert_eq!(short("/home/me"), "~");
        assert_eq!(short("/home/me2/code"), "/home/me2/code");
        let unknown = short_path(Path::new("/home/me/code"), None);
        assert_eq!(unknown, "/home/me/code");
    }

    #[test]
    fn a_button_shows_the_keys_that_the_user_chose() {
        let mut prefs = Prefs::default();
        let shown = |prefs: &Prefs| shortcut(prefs, "sessions.new", "alt-n");
        let own = Kbd::format(&keys("alt-n").unwrap());
        assert_eq!(shown(&prefs), Some(own.into()));
        let mut choose = |keys: &str| {
            let name = "sessions.new".to_string();
            prefs.shortcuts.insert(name, keys.to_string());
            shown(&prefs)
        };
        let other = Kbd::format(&keys("alt-m").unwrap());
        assert_eq!(choose("alt-m"), Some(other.into()));
        assert_eq!(choose(""), None);
    }
}
