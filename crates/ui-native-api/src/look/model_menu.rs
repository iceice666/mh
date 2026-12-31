use std::rc::Rc;

use contract_llm::ModelId;
use gpui::{
    Anchor, AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _,
    WeakEntity, Window, div,
};
use gpui_component::button::Button;
use gpui_component::input::{InputEvent, InputState};
use gpui_component::popover::{Popover, PopoverState};
use gpui_component::{h_flex, v_flex};

use super::{colors, field, row, u};

/// The models visible to the user in the composer or the settings.
pub struct ModelMenu {
    pub models: Vec<ModelId>,
    pub recent: Vec<ModelId>,
    pub current: Option<ModelId>,
    pub default: &'static str,
}

type Choose = Rc<dyn Fn(Option<ModelId>, &mut App)>;

impl ModelMenu {
    pub fn popover(
        self,
        trigger: Button,
        anchor: Anchor,
        choose: impl Fn(Option<ModelId>, &mut App) + 'static,
    ) -> AnyElement {
        let menu = Rc::new(self);
        let choose: Choose = Rc::new(choose);
        Popover::new("model-menu")
            .anchor(anchor)
            .trigger(trigger)
            .content(move |_, window, cx| {
                let popup = cx.weak_entity();
                window.use_keyed_state("model-search", cx, |window, cx| {
                    let search = cx.new(|cx| {
                        InputState::new(window, cx).placeholder("Search providers and models")
                    });
                    cx.subscribe_in(
                        &search,
                        window,
                        |picker: &mut Picker, _, event, window, cx| match event {
                            InputEvent::Change => cx.notify(),
                            InputEvent::PressEnter { .. } => {
                                if let Some(id) = picker.matches(cx).first() {
                                    picker.select(Some((*id).clone()), window, cx);
                                }
                            }
                            _ => {}
                        },
                    )
                    .detach();
                    search.update(cx, |input, cx| input.focus(window, cx));
                    Picker {
                        menu: menu.clone(),
                        search,
                        provider: None,
                        popup,
                        choose: choose.clone(),
                    }
                })
            })
            .into_any_element()
    }
}

struct Picker {
    menu: Rc<ModelMenu>,
    search: Entity<InputState>,
    provider: Option<String>,
    popup: WeakEntity<PopoverState>,
    choose: Choose,
}

impl Picker {
    fn matches(&self, cx: &App) -> Vec<&ModelId> {
        let query = self.search.read(cx).value().trim().to_lowercase();
        let mut models: Vec<_> = self
            .menu
            .models
            .iter()
            .filter(|id| {
                self.provider
                    .as_ref()
                    .is_none_or(|p| p == id.provider.as_str())
                    && (query.is_empty() || id.to_string().to_lowercase().contains(&query))
            })
            .collect();
        // Keep recents first without duplicating them or reviving hidden models.
        let recent = &self.menu.recent;
        if !recent.is_empty() && self.provider.is_none() && query.is_empty() {
            models.sort_by_key(|id| recent.iter().position(|m| m == *id).unwrap_or(usize::MAX));
        }
        models
    }

    fn select(&self, id: Option<ModelId>, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.popup.update(cx, |popup, cx| popup.dismiss(window, cx));
        (self.choose)(id, cx);
    }
}

impl Render for Picker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let heading = |text| {
            div()
                .flex_none()
                .px(u(8.))
                .py(u(4.))
                .text_size(u(12.))
                .text_color(c.muted)
                .child(text)
        };
        let mut providers = vec![None];
        for id in &self.menu.models {
            let provider = Some(id.provider.as_str());
            if !providers.contains(&provider) {
                providers.push(provider);
            }
        }
        let filters = providers.into_iter().enumerate().map(|(i, provider)| {
            let provider = provider.map(str::to_owned);
            let label = provider.clone().unwrap_or_else(|| "All providers".into());
            row(
                ("provider", i),
                label.clone(),
                provider == self.provider,
                div().truncate().child(label),
            )
            .flex_none()
            .on_click(cx.listener(move |picker, _, window, cx| {
                picker.provider = provider.clone();
                picker
                    .search
                    .update(cx, |input, cx| input.focus(window, cx));
                cx.notify();
            }))
        });
        let mut models = v_flex().id("models").flex_1().min_h_0().overflow_y_scroll();
        let item = |i, id: Option<ModelId>| {
            let label = id
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_else(|| self.menu.default.into());
            let text = match (&id, &self.provider) {
                (Some(id), Some(_)) => id.model.clone(),
                _ => label.clone(),
            };
            row(
                ("model", i),
                label,
                id == self.menu.current,
                div().truncate().child(text),
            )
            .flex_none()
            .on_click(
                cx.listener(move |picker, _, window, cx| picker.select(id.clone(), window, cx)),
            )
        };
        let matches = self.matches(cx);
        let all = self.search.read(cx).value().trim().is_empty() && self.provider.is_none();
        if all {
            models = models.child(item(0, None));
        }
        let mut recent = all
            && matches
                .first()
                .is_some_and(|id| self.menu.recent.contains(id));
        if recent {
            models = models.child(heading("Recent"));
        }
        if matches.is_empty() {
            models = models.child(
                heading("No matching models")
                    .id("no-models")
                    .role(gpui::Role::Label)
                    .aria_label("No matching models"),
            );
        }
        for (i, id) in matches.into_iter().enumerate() {
            if recent && !self.menu.recent.contains(id) {
                models = models.child(heading("Other models"));
                recent = false;
            }
            models = models.child(item(i + 1, Some(id.clone())));
        }
        let left = v_flex()
            .w_1_3()
            .h_full()
            .pr(u(6.))
            .border_r_1()
            .border_color(c.line)
            .child(heading("Provider"))
            .child(
                v_flex()
                    .id("providers")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(filters),
            );
        let right = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(heading("Models"))
            .child(models);
        let size = window.viewport_size();
        v_flex()
            .w(u(480.))
            .max_w(size.width * 0.85)
            .gap(u(8.))
            .text_size(u(13.))
            .child(field(&self.search, 30.).cleanable(true))
            .child(
                h_flex()
                    .gap(u(6.))
                    .h(u(260.))
                    .max_h(size.height * 0.5)
                    .child(left)
                    .child(right),
            )
    }
}
