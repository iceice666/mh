//! Tabs declared by plugins. Only the shell creates elements and dispatches clicks.

use contract_ui::{Component, ContributionId, DataContribution, Panel, Slot};
use gpui::{
    AppContext as _, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, Role, StatefulInteractiveElement as _, Styled as _, WeakEntity, Window, div,
};
use gpui_component::v_flex;
use ui_native_api::ViewInfo;
use ui_native_api::look::{button, colors, u};

use crate::commands::{Contributions, Side};
use crate::window::{Placed, Shell};

struct PanelView {
    shell: WeakEntity<Shell>,
    side: Side,
    id: ContributionId,
    panel: Panel,
}

/// Keep the entity and scroll position across feed snapshots. A removal drops the view.
pub fn tabs(items: &Contributions, previous: &[Placed], cx: &mut Context<Shell>) -> Vec<Placed> {
    let mut tabs = Vec::new();
    for (side, contribution) in items.all() {
        let DataContribution::Panel(panel) = &contribution.item else {
            continue;
        };
        if let Err(reason) = panel.validate() {
            tracing::warn!(plugin = contribution.plugin, reason, "invalid panel");
            continue;
        }
        let id = &contribution.id;
        let name = format!("panel.{side:?}.{}", id.0);
        let previous = previous.iter().find(|tab| tab.info.name == name);
        let existing = previous.and_then(|tab| tab.view.clone().downcast::<PanelView>().ok());
        let view = if let Some(view) = existing {
            if view.read(cx).panel != *panel {
                view.update(cx, |view, cx| {
                    view.panel = panel.clone();
                    cx.notify();
                });
            }
            view
        } else {
            let shell = cx.weak_entity();
            cx.new(|_| PanelView {
                shell,
                side,
                id: id.clone(),
                panel: panel.clone(),
            })
        };
        tabs.push(Placed {
            slot: Slot::PanelBottom,
            plugin: contribution.plugin.clone(),
            id: id.clone(),
            info: ViewInfo::new(name, panel.title.clone()),
            view: view.into(),
        });
    }
    tabs
}

impl Render for PanelView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let rows = self
            .panel
            .children
            .iter()
            .enumerate()
            .map(|(index, child)| {
                let row = div().flex_none().w_full();
                match child {
                    Component::Heading { text } => row
                        .id(("heading", index))
                        .role(Role::Heading)
                        .aria_label(text.clone())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(u(15.))
                        .child(text.clone())
                        .into_any_element(),
                    Component::Text { text } => row
                        .id(("text", index))
                        .role(Role::Label)
                        .aria_label(text.clone())
                        .child(text.clone())
                        .into_any_element(),
                    Component::Divider => row.h(gpui::px(1.)).bg(c.line).into_any_element(),
                    Component::Button { label, action } => {
                        let action = action.clone();
                        let click = cx.listener(move |view, _, _, cx| {
                            let _ = view.shell.update(cx, |shell, _| {
                                shell.invoke(view.side, view.id.clone(), action.clone());
                            });
                        });
                        row.child(
                            button(("button", index), label.clone())
                                .accessibility_label(label.clone())
                                .on_click(click),
                        )
                        .into_any_element()
                    }
                }
            });
        v_flex()
            .id("plugin-panel")
            .size_full()
            .overflow_y_scroll()
            .p(u(16.))
            .gap(u(10.))
            .text_color(c.text)
            .text_size(u(13.))
            .children(rows)
    }
}
