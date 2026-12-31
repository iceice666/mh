//! A text trigger in the composer, and a gated shifter when it opens.

use contract_agent::Effort;
use gpui::{
    Anchor, AnyElement, Context, FocusHandle, FontWeight, InteractiveElement as _, IntoElement,
    KeyDownEvent, MouseButton, MouseUpEvent, ParentElement as _, Render, Role,
    StatefulInteractiveElement as _, Styled as _, WeakEntity, Window, div,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::popover::{Popover, PopoverState};
use gpui_component::{Disableable as _, h_flex, v_flex};
use ui_native_api::look::{colors, u};

use super::{Chat, chooser};

const WIDTH: f32 = 84.;
const HEIGHT: f32 = 30.;
const GAP: f32 = 18.;
const RAIL: f32 = 4.;

impl Chat {
    pub(super) fn effort_shifter(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (model, current, _) = self.settings();
        let levels = &self.info(&model)?.efforts;
        if levels.is_empty() {
            return None;
        }
        let name = current
            .as_ref()
            .map_or_else(|| "Default".into(), Effort::to_string);
        let shown = div().max_w(u(110.)).truncate().child(name.clone());
        let button = chooser("effort", format!("Effort {name}"), shown, cx);
        if self.transcript.turn.is_some() {
            return Some(button.disabled(true).into_any_element());
        }
        let chat = cx.weak_entity();
        let levels = levels.clone();
        let selected = levels
            .iter()
            .position(|level| Some(level) == current.as_ref());
        let popup = Popover::new("effort-shifter")
            .anchor(Anchor::BottomCenter)
            .trigger(button)
            .content(move |_, window, cx| {
                let popup = cx.weak_entity();
                window.use_keyed_state("gears", cx, |window, cx| {
                    let focus = cx.focus_handle();
                    window.focus(&focus, cx);
                    Shifter {
                        chat: chat.clone(),
                        popup,
                        focus,
                        stops: layout(&levels),
                        levels: levels.clone(),
                        selected,
                        cursor: selected,
                        pressed: None,
                    }
                })
            });
        Some(popup.into_any_element())
    }
}

/// Coordinates in the gate. Each stop is linked to its parent by one rail.
#[derive(Debug, Clone, Copy)]
struct Stop {
    col: usize,
    row: usize,
    parent: Option<usize>,
}

/// Keep the main gears together. Lower levels approach the first from the
/// left; a higher level branches right from the preceding main gear. Extend
/// a branch vertically when it has more than one stop.
fn layout(levels: &[Effort]) -> Vec<Stop> {
    let main = |level: &Effort| matches!(level.0.as_str(), "medium" | "high" | "max");
    let has_main = levels.iter().any(main);
    let mut stops = Vec::new();
    let mut trunk = None;
    let mut row = 0;
    for (i, level) in levels.iter().enumerate() {
        let stop = if !has_main || main(level) {
            let stop = Stop {
                col: 1,
                row,
                parent: trunk,
            };
            trunk = Some(i);
            row += 1;
            stop
        } else if trunk.is_none() {
            // The last stop on the left is level with the first on the trunk.
            row = i;
            Stop {
                col: 0,
                row,
                parent: Some(i + 1),
            }
        } else {
            let y = if trunk == Some(i - 1) { row - 1 } else { row };
            row = y + 1;
            Stop {
                col: 2,
                row: y,
                parent: Some(i - 1),
            }
        };
        stops.push(stop);
    }
    stops
}

struct Shifter {
    chat: WeakEntity<Chat>,
    popup: WeakEntity<PopoverState>,
    focus: FocusHandle,
    levels: Vec<Effort>,
    stops: Vec<Stop>,
    selected: Option<usize>,
    cursor: Option<usize>,
    pressed: Option<usize>,
}

impl Shifter {
    fn select(&self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.popup.update(cx, |popup, cx| popup.dismiss(window, cx));
        let level = &self.levels[at];
        let _ = self.chat.update(cx, |chat, cx| {
            let (model, current, _) = chat.settings();
            if chat.transcript.turn.is_none()
                && current.as_ref() != Some(level)
                && chat
                    .info(&model)
                    .is_some_and(|info| info.efforts.contains(level))
            {
                chat.set_model(chat.selected().0, Some(level.clone()), cx);
            }
        });
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let key = event.keystroke.key.as_str();
        let next = match key {
            "enter" | "space" => {
                cx.stop_propagation();
                if let Some(at) = self.cursor {
                    self.select(at, window, cx);
                }
                return;
            }
            "home" => self.stops.iter().position(|s| s.col == 1),
            "end" => self.stops.iter().rposition(|s| s.col == 1),
            "up" | "down" | "left" | "right" => {
                let here = self.cursor.unwrap_or(0);
                let stop = self.stops[here];
                self.stops.iter().enumerate().position(|(i, s)| {
                    (s.parent == Some(here) || stop.parent == Some(i))
                        && match key {
                            "up" => s.row < stop.row,
                            "down" => s.row > stop.row,
                            "left" => s.col < stop.col,
                            _ => s.col > stop.col,
                        }
                })
            }
            _ => return,
        };
        cx.stop_propagation();
        self.cursor = next.or(self.cursor).or(Some(0));
        cx.notify();
    }

    fn cancel_drag(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.pressed.take().is_some() {
            self.cursor = self.selected;
            cx.notify();
        }
    }

    fn gear(&self, at: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let c = colors(cx);
        let level = &self.levels[at];
        let title = match level.0.as_str() {
            "medium" => "Med".to_string(),
            "xhigh" => "XHigh".to_string(),
            other => {
                let mut s = other.to_string();
                if let Some(initial) = s.get_mut(..1) {
                    initial.make_ascii_uppercase();
                }
                s
            }
        };
        let main = self.stops[at].col == 1;
        let active = self.cursor == Some(at);
        let button = Button::new(("gear", at));
        let button = if active {
            button.primary()
        } else {
            button
                .ghost()
                .bg(if main { c.track } else { c.panel })
                .text_color(if main { c.text } else { c.second })
                .border_1()
                .border_color(c.edge)
        };
        let grip = || {
            v_flex()
                .gap(u(2.))
                .children((0..3).map(|_| div().w(u(6.)).h(u(1.)).bg(c.ground.opacity(0.6))))
        };
        let handle = main && active;
        let face = h_flex()
            .justify_center()
            .gap(u(5.))
            .text_size(u(12.))
            .font_weight(if main || active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            })
            .children(handle.then(grip))
            .child(div().truncate().child(title))
            .children(handle.then(grip));
        let button = button
            .w_full()
            .h(u(HEIGHT))
            .px(u(4.))
            .rounded(gpui::px(8.))
            .tab_stop(false)
            .accessibility_label(format!("Set effort to {level}"))
            .aria_selected(self.selected == Some(at))
            .on_click(cx.listener(move |picker, _, window, cx| picker.select(at, window, cx)))
            .child(face);
        // A drag previews stops under the pointer but commits just once.
        div()
            .id(("gear-target", at))
            .w_full()
            .on_hover(cx.listener(move |picker, over, _, cx| {
                if picker.pressed.is_some() && *over {
                    picker.cursor = Some(at);
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |picker, _, _, cx| {
                    picker.pressed = Some(at);
                    picker.cursor = Some(at);
                    cx.notify();
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |picker, _, window, cx| {
                    if picker.pressed.take().is_some_and(|from| from != at) {
                        picker.select(at, window, cx);
                    }
                }),
            )
            .child(button)
    }
}

impl Render for Shifter {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let first = self.stops.iter().map(|s| s.col).min().unwrap_or(1);
        let last = self.stops.iter().map(|s| s.col).max().unwrap_or(1);
        let bottom = self.stops.iter().map(|s| s.row).max().unwrap_or(0);
        let x = |s: Stop| (s.col - first) as f32 * (WIDTH + GAP);
        let y = |s: Stop| s.row as f32 * (HEIGHT + GAP);
        let mut gate = div()
            .relative()
            .flex_none()
            .w(u(WIDTH + (last - first) as f32 * (WIDTH + GAP)))
            .h(u(HEIGHT + bottom as f32 * (HEIGHT + GAP)));
        for &s in &self.stops {
            if let Some(parent) = s.parent {
                let p = self.stops[parent];
                gate = gate.child(
                    div()
                        .absolute()
                        .rounded_full()
                        .bg(c.heavy_edge)
                        .left(u(x(s).min(x(p)) + (WIDTH - RAIL) / 2.))
                        .top(u(y(s).min(y(p)) + (HEIGHT - RAIL) / 2.))
                        .w(u((x(s) - x(p)).abs() + RAIL))
                        .h(u((y(s) - y(p)).abs() + RAIL)),
                );
            }
        }
        for (at, &stop) in self.stops.iter().enumerate() {
            gate = gate.child(
                div()
                    .absolute()
                    .left(u(x(stop)))
                    .top(u(y(stop)))
                    .w(u(WIDTH))
                    .child(self.gear(at, cx)),
            );
        }
        div()
            .id("effort-gate")
            .role(Role::Group)
            .aria_label("Reasoning effort")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::cancel_drag))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::cancel_drag))
            .max_w(window.viewport_size().width * 0.85)
            .overflow_x_scroll()
            .max_h(window.viewport_size().height * 0.65)
            .overflow_y_scroll()
            .child(gate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rails_stay_connected_when_gears_are_missing_or_unusual() {
        for names in [
            "low",
            "low high",
            "none low medium high",
            "medium high max",
            "low medium high xhigh max ultra persistent",
            "fast deep slow",
            "none low medium custom another high max",
        ] {
            let levels: Vec<_> = names
                .split_whitespace()
                .map(|name| Effort(name.into()))
                .collect();
            let stops = layout(&levels);
            assert_eq!(stops.len(), levels.len());
            assert_eq!(stops.iter().filter(|s| s.parent.is_none()).count(), 1);
            for (i, s) in stops.iter().enumerate() {
                assert!(!stops[..i].iter().any(|p| (p.col, p.row) == (s.col, s.row)));
                if let Some(parent) = s.parent {
                    let p = stops[parent];
                    assert_ne!(s.col == p.col, s.row == p.row);
                }
            }
        }
    }
}
