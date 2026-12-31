//! The parts of a page in the settings. The pages of all plugins are made of them, so
//! that the settings look like one thing.

use gpui::{
    AnyElement, App, Div, ElementId, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Role, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
    div,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{h_flex, v_flex};

use super::{colors, u};

/// A page: its title, a sentence about it, and the sections that the caller adds.
/// `machine` is the server that the page is about, or an empty text when the window has
/// no name for it.
pub fn page(
    title: impl Into<SharedString>,
    about: impl Into<SharedString>,
    machine: &str,
    cx: &App,
) -> Stateful<Div> {
    let c = colors(cx);
    let (title, about) = (title.into(), about.into());
    let heading = div()
        .flex_1()
        .min_w_0()
        .text_size(u(22.))
        .line_height(u(29.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(title.clone());
    let machine = (!machine.is_empty()).then(|| {
        let text = SharedString::from(format!("On {machine}"));
        let line = div().id("machine").role(Role::Label);
        let line = line.aria_label(text.clone()).child(text);
        line.text_size(u(12.)).text_color(c.second)
    });
    let about = (!about.is_empty()).then(|| div().text_color(c.second).child(about));
    v_flex()
        .id("page")
        .role(Role::Group)
        .aria_label(title)
        .w_full()
        .max_w(u(840.))
        .mx_auto()
        .px(u(40.))
        .pt(u(28.))
        .pb(u(36.))
        .gap(u(24.))
        .text_size(u(13.))
        .child(
            v_flex()
                .gap(u(8.))
                .child(h_flex().gap(u(12.)).child(heading).children(machine))
                .children(about),
        )
}

/// A part of a page with a title of its own. `right` stands at the other end of it.
pub fn section(title: impl Into<SharedString>, right: Option<AnyElement>) -> Div {
    let title = div()
        .flex_1()
        .min_w_0()
        .font_weight(FontWeight::SEMIBOLD)
        .child(title.into());
    v_flex()
        .w_full()
        .gap(u(8.))
        .child(h_flex().w_full().gap(u(12.)).child(title).children(right))
}

/// A button that is only a small text, for the end of a [`section`].
pub fn link(id: impl Into<ElementId>, text: impl Into<SharedString>, cx: &App) -> Button {
    let text = text.into();
    let shown = div().text_size(u(12.)).text_color(colors(cx).second);
    Button::new(id)
        .ghost()
        .h(u(20.))
        .px(u(6.))
        // The text ends where the box below it ends.
        .mr(u(-6.))
        .accessibility_label(text.clone())
        .child(shown.child(text))
}

/// A box with one row below the other.
pub fn rows(rows: impl IntoIterator<Item = AnyElement>, cx: &App) -> Div {
    let line = colors(cx).line;
    let rows = rows.into_iter().enumerate().map(|(at, row)| {
        let place = div().w_full().min_w_0().child(row);
        match at {
            0 => place,
            _ => place.border_t_1().border_color(line),
        }
    });
    v_flex()
        .w_full()
        .border_1()
        .border_color(line)
        .rounded(u(10.))
        .children(rows)
}

/// One setting: what it is on the left, with a sentence about it, and the control on the
/// right.
pub fn row(
    title: impl IntoElement,
    about: impl IntoElement,
    control: impl IntoElement,
    cx: &App,
) -> Div {
    let about = div()
        .text_size(u(12.))
        .text_color(colors(cx).second)
        .child(about);
    h_flex()
        .w_full()
        .min_h(u(60.))
        .px(u(16.))
        .py(u(10.))
        .gap(u(16.))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(div().font_weight(FontWeight::MEDIUM).child(title))
                .child(about),
        )
        .child(h_flex().flex_none().gap(u(8.)).child(control))
}

/// A row that says why there is nothing to list.
pub fn empty_row(text: impl Into<SharedString>, cx: &App) -> AnyElement {
    let text = text.into();
    div()
        .id("nothing")
        .role(Role::Status)
        .aria_label(text.clone())
        .px(u(16.))
        .py(u(12.))
        .text_color(colors(cx).muted)
        .child(text)
        .into_any_element()
}
