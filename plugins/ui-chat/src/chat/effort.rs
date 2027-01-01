//! A text trigger in the composer, and a gated shifter when it opens.

use std::time::{Duration, Instant};

use contract_agent::Effort;
use gpui::{
    Anchor, AnyElement, App, Bounds, ClickEvent, Context, Div, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, MouseMoveEvent, MouseUpEvent,
    ParentElement as _, Pixels, Point, Render, RenderOnce, Role, StatefulInteractiveElement as _,
    Styled as _, WeakEntity, Window, div,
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
        let selected = levels
            .iter()
            .position(|level| Some(level) == current.as_ref());
        let shown = div().child(Dial {
            name: name.clone(),
            selected,
        });
        let button = chooser("effort", format!("Effort {name}"), shown, cx);
        if self.transcript.turn.is_some() {
            return Some(button.disabled(true).into_any_element());
        }
        let chat = cx.weak_entity();
        let levels = levels.clone();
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
                        pressed: false,
                        targets: Vec::new(),
                        slide: None,
                    }
                })
            });
        Some(popup.into_any_element())
    }
}

/// Roll only when the value actually changes. An existing session can take
/// a moment to report the new setting after the popover has closed.
#[derive(IntoElement)]
struct Dial {
    name: String,
    selected: Option<usize>,
}

#[derive(Clone)]
struct Roll {
    previous: String,
    travel: f32,
    start: Instant,
}

impl RenderOnce for Dial {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        const HEIGHT: f32 = 18.;
        const TIME: Duration = Duration::from_millis(140);
        let now = Instant::now();
        let mut drum = div()
            .relative()
            .h(u(HEIGHT))
            .line_height(u(HEIGHT))
            .max_w(u(110.))
            .overflow_hidden();
        let mut offset = 0.;
        let name = self.name.clone();
        let roll = window.with_global_id("effort-dial".into(), |id, window| {
            window.with_element_state(id, |state: Option<(Dial, Option<Roll>)>, _| {
                let roll = match state {
                    Some((old, _)) if old.name != self.name => Some(Roll {
                        previous: old.name,
                        travel: if self.selected > old.selected {
                            -HEIGHT
                        } else {
                            HEIGHT
                        },
                        start: now,
                    }),
                    Some((_, roll)) => roll,
                    None => None,
                };
                let roll = roll.filter(|r| !cx.reduce_motion() && now - r.start < TIME);
                (roll.clone(), (self, roll))
            })
        });
        if let Some(r) = roll {
            window.request_animation_frame();
            let t = (now - r.start).as_secs_f32() / TIME.as_secs_f32();
            offset = -r.travel * (1. - t).powi(3);
            drum = drum.child(
                div()
                    .absolute()
                    .top(u(offset + r.travel))
                    .whitespace_nowrap()
                    .child(r.previous),
            );
        }
        // Only the incoming word sets the width, so the chevron and
        // neighbouring controls stay still throughout the roll.
        drum.child(div().relative().top(u(offset)).truncate().child(name))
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
    // Count from the bottom so that stronger gears sit higher. Keep the
    // provider's indices intact for selection and the links between stops.
    for stop in &mut stops {
        stop.row = row - 1 - stop.row;
    }
    stops
}

/// The gate is a tree. Join the two paths to the root at their first
/// shared stop, so even a jump between branches follows the rails.
fn route(stops: &[Stop], from: usize, to: usize) -> Vec<usize> {
    let ancestors =
        |at: usize| std::iter::successors(Some(at), |&i| stops[i].parent).collect::<Vec<_>>();
    let mut path = ancestors(from);
    let mut tail = ancestors(to);
    let shared = path
        .iter()
        .rev()
        .zip(tail.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    path.truncate(path.len() - shared + 1); // Keep the junction once.
    tail.truncate(tail.len() - shared);
    path.extend(tail.into_iter().rev());
    path
}

struct Slide {
    path: Vec<usize>,
    // A new drag target may arrive partway along the first rail.
    offset: f32,
    start: Instant,
}

impl Slide {
    const TIME: Duration = Duration::from_millis(160);

    /// The current rail and the fraction travelled along it. Ease out,
    /// overshoot the last detent slightly, then settle back into place.
    fn position(&self, now: Instant) -> Option<(usize, f32)> {
        let t = (now - self.start).as_secs_f32() / Self::TIME.as_secs_f32();
        if t >= 1. {
            return None;
        }
        let end = self.path.len() - 1;
        let travel = end as f32 - self.offset;
        // Keep the rebound independent of how many rails we crossed.
        let remaining = (1. - t).powi(2) * (1. - 1.6 * t);
        let scale = if remaining < 0. {
            3. * travel.min(1.)
        } else {
            travel
        };
        let distance = end as f32 - remaining * scale;
        let rail = (distance as usize).min(end - 1);
        Some((rail, distance - rail as f32))
    }

    fn towards(
        stops: &[Stop],
        from: usize,
        to: usize,
        previous: Option<&Self>,
        now: Instant,
    ) -> Self {
        // Resume from the moving handle, not from its last destination.
        let (from, next, mut offset) = match previous {
            Some(slide) if let Some((i, t)) = slide.position(now) => {
                (slide.path[i], Some(slide.path[i + 1]), t.min(1.))
            }
            _ => (from, None, 0.),
        };
        let mut path = route(stops, from, to);
        if let Some(next) = next
            && path.get(1) != Some(&next)
        {
            path.insert(0, next);
            offset = 1. - offset;
        }
        Self {
            path,
            offset,
            start: now,
        }
    }
}

struct Shifter {
    chat: WeakEntity<Chat>,
    popup: WeakEntity<PopoverState>,
    focus: FocusHandle,
    levels: Vec<Effort>,
    stops: Vec<Stop>,
    selected: Option<usize>,
    cursor: Option<usize>,
    pressed: bool,
    targets: Vec<Bounds<Pixels>>,
    slide: Option<Slide>,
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
            "home" => self.stops.iter().rposition(|s| s.col == 1),
            "end" => self.stops.iter().position(|s| s.col == 1),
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
        self.preview(next.or(self.cursor).or(Some(0)), cx);
    }

    fn preview(&mut self, next: Option<usize>, cx: &mut Context<Self>) {
        if self.cursor == next {
            return;
        }
        self.slide = match (self.cursor, next) {
            (Some(from), Some(to)) if !cx.reduce_motion() => Some(Slide::towards(
                &self.stops,
                from,
                to,
                self.slide.as_ref(),
                Instant::now(),
            )),
            _ => None,
        };
        self.cursor = next;
        cx.notify();
    }

    // Extend each button halfway into the gap. Use its painted bounds so
    // scrolling and changes in the text size don't move the magnets.
    fn nearest(&self, at: Point<Pixels>) -> Option<usize> {
        self.targets
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                b.dilate(b.size.height * (GAP / (2. * HEIGHT)) + gpui::px(1.))
                    .contains(&at)
            })
            .min_by(|(_, a), (_, b)| {
                (a.center() - at)
                    .magnitude()
                    .total_cmp(&(b.center() - at).magnitude())
            })
            .map(|(i, _)| i)
    }

    fn drag(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.pressed
            && let Some(at) = self.nearest(event.position)
        {
            self.preview(Some(at), cx);
        }
    }

    fn release(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.pressed
            && let Some(at) = self.nearest(event.position)
        {
            self.pressed = false;
            self.select(at, window, cx);
        } else {
            self.cancel_drag(event, window, cx);
        }
    }

    fn cancel_drag(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.pressed {
            self.pressed = false;
            self.preview(self.selected, cx);
        }
    }

    fn face(&self, at: usize, active: bool, cx: &App) -> Div {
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
        let grip = || {
            v_flex()
                .gap(u(2.))
                .children((0..3).map(|_| div().w(u(6.)).h(u(1.)).bg(c.ground.opacity(0.6))))
        };
        let handle = main && active;
        h_flex()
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
            .children(handle.then(grip))
    }

    fn gear(&self, at: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let c = colors(cx);
        let level = &self.levels[at];
        let main = self.stops[at].col == 1;
        let active = self.cursor == Some(at) && self.slide.is_none();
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
        let button = button
            .w_full()
            .h(u(HEIGHT))
            .px(u(4.))
            .rounded(gpui::px(8.))
            .tab_stop(false)
            .accessibility_label(format!("Set effort to {level}"))
            .aria_selected(self.selected == Some(at))
            .on_click(cx.listener(move |picker, event, window, cx| {
                // The gate handles mouse releases, including those between buttons.
                if !matches!(event, ClickEvent::Mouse(_)) {
                    picker.select(at, window, cx);
                }
            }))
            // The moving handle already carries the destination label.
            .children((self.cursor != Some(at) || active).then(|| self.face(at, active, cx)));
        div()
            .w_full()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |picker, _, _, cx| {
                    picker.pressed = true;
                    picker.preview(Some(at), cx);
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
        let position = self.slide.as_ref().and_then(|slide| {
            let (i, t) = slide.position(Instant::now())?;
            let a = self.stops[slide.path[i]];
            let b = self.stops[slide.path[i + 1]];
            Some((x(a) + (x(b) - x(a)) * t, y(a) + (y(b) - y(a)) * t))
        });
        let position = position.filter(|_| !cx.reduce_motion());
        if position.is_none() {
            self.slide = None;
        }
        let mut targets = div()
            .absolute()
            .size_full()
            .on_children_prepainted(cx.processor(|picker, bounds, _, _| picker.targets = bounds));
        for (at, &stop) in self.stops.iter().enumerate() {
            targets = targets.child(
                div()
                    .absolute()
                    .left(u(x(stop)))
                    .top(u(y(stop)))
                    .w(u(WIDTH))
                    .child(self.gear(at, cx)),
            );
        }
        gate = gate.child(targets);
        // Only the handle moves. The buttons, their hit boxes and the
        // accessibility tree remain in place throughout the slide.
        if let (Some((x, y)), Some(at)) = (position, self.cursor) {
            window.request_animation_frame();
            gate = gate.child(
                h_flex()
                    .absolute()
                    .left(u(x))
                    .top(u(y))
                    .w(u(WIDTH))
                    .h(u(HEIGHT))
                    .px(u(4.))
                    .justify_center()
                    .rounded(gpui::px(8.))
                    .bg(c.accent)
                    .text_color(c.ground)
                    .child(self.face(at, true, cx)),
            );
        }
        div()
            .id("effort-gate")
            .role(Role::Group)
            .aria_label("Reasoning effort")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .on_mouse_move(cx.listener(Self::drag))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::release))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::cancel_drag))
            // Room for the rebound before the scroll viewport clips it.
            .px(u(4.))
            .py(u(2.))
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
    fn a_slide_follows_the_junctions_and_can_reverse_mid_rail() {
        let levels = [
            "low",
            "medium",
            "high",
            "xhigh",
            "max",
            "ultra",
            "persistent",
        ]
        .map(|name| Effort(name.into()));
        let stops = layout(&levels);
        let start = Instant::now();
        let up = Slide::towards(&stops, 3, 6, None, start);
        assert_eq!(up.path, [3, 2, 4, 5, 6]);
        assert_eq!(up.position(start), Some((0, 0.)));

        // Still travelling from XHigh to High when the pointer turns back.
        let turn = start + Duration::from_millis(8);
        let (rail, t) = up.position(turn).unwrap();
        assert_eq!(rail, 0);
        assert!(t > 0. && t < 1.);
        let back = Slide::towards(&stops, 6, 3, Some(&up), turn);
        assert_eq!(back.path, [2, 3]);
        assert_eq!(back.position(turn), Some((0, 1. - t)));
        let (_, rebound) = back.position(turn + Duration::from_millis(120)).unwrap();
        assert!(rebound > 1. && rebound < 1.05);
        assert!(back.position(turn + Slide::TIME).is_none());
    }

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
