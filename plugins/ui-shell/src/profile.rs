//! The local profile of this window. Both tabs edit the same TOML draft.

use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Role, StatefulInteractiveElement as _, Styled as _, Subscription,
    Task, Window, div,
};
use gpui_component::button::ButtonVariants as _;
use gpui_component::input::{Editor, EditorState, InputEvent, InputState};
use gpui_component::switch::Switch;
use gpui_component::{Disableable as _, Sizable as _, h_flex, v_flex};
use mh_profile::{ConfigError, Document, Form, Profiles};
use tokio::sync::watch;
use ui_native_api::look::{button, colors, field, segment, segments, settings, u};
use ui_native_api::{ViewFactory, ViewInfo};

type Save = dyn Fn(&Document, &str) -> Result<Document, String> + Send + Sync;

/// The host knows how to check all plugin settings and apply a saved profile.
#[derive(Clone)]
pub struct ProfileEditor {
    pub profiles: Profiles,
    pub name: String,
    pub known: Vec<&'static str>,
    pub status: watch::Receiver<String>,
    pub save: Arc<Save>,
}

pub fn page(editor: ProfileEditor) -> (ViewInfo, ViewFactory) {
    let info = ViewInfo::new("settings.profile", "Profile").in_group("This window");
    let view = ViewFactory::new(move |window, cx| Page::new(editor, window, cx));
    (info, view)
}

struct Page {
    editor: ProfileEditor,
    original: Option<Document>,
    toml: Entity<EditorState>,
    in_toml: bool,
    form: Form,
    providers: Entity<InputState>,
    default_model: Entity<InputState>,
    small_model: Entity<InputState>,
    dirty: bool,
    conflict: Option<String>,
    removing: Option<String>,
    error: Option<String>,
    _subscriptions: Vec<Subscription>,
    _watch: Task<()>,
}

fn errors(errors: Vec<ConfigError>) -> String {
    errors
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

impl Page {
    fn new(editor: ProfileEditor, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut status = editor.status.clone();
        let watch = cx.spawn_in(window, async move |page, cx| {
            while status.changed().await.is_ok() {
                let shown = page.update_in(cx, |page: &mut Self, window, cx| {
                    page.refresh(window, cx);
                    cx.notify();
                });
                if shown.is_err() {
                    break;
                }
            }
        });
        let toml = cx.new(|cx| EditorState::new(window, cx).language("toml"));
        let mut subscriptions =
            vec![
                cx.subscribe(&toml, |page: &mut Self, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        page.changed(cx);
                    }
                }),
            ];
        let mut input = |hint: &'static str| {
            let field = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
            subscriptions.push(cx.subscribe(&field, |page, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    page.changed(cx);
                }
            }));
            field
        };
        let mut page = Self {
            editor,
            original: None,
            toml,
            in_toml: false,
            form: Form::default(),
            providers: input("openai, anthropic"),
            default_model: input("provider/model"),
            small_model: input("provider/model"),
            dirty: false,
            conflict: None,
            removing: None,
            error: None,
            _subscriptions: subscriptions,
            _watch: watch,
        };
        page.refresh(window, cx);
        page
    }

    fn readonly(&self) -> bool {
        self.conflict.is_some() || self.original.as_ref().is_none_or(|doc| doc.readonly)
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        if !self.readonly() {
            self.dirty = match self.draft(cx) {
                Ok(text) => self.original.as_ref().is_none_or(|doc| doc.text != text),
                Err(_) => true,
            };
            self.error = None;
            self.removing = None;
            cx.notify();
        }
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.editor.profiles.document(&self.editor.name) {
            Ok(doc) if self.original.as_ref() == Some(&doc) => self.conflict = None,
            Ok(doc) if self.dirty => {
                self.removing = None;
                self.conflict = Some(doc.source);
            }
            Ok(doc) => self.open(doc, window, cx),
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    fn open(&mut self, doc: Document, window: &mut Window, cx: &mut Context<Self>) {
        self.toml.update(cx, |state, cx| {
            state.set_value(doc.text.clone(), window, cx)
        });
        self.original = Some(doc);
        self.conflict = None;
        self.error = None;
        self.dirty = false;
        self.removing = None;
        if !self.in_toml {
            self.show_form(window, cx);
        }
        cx.notify();
    }

    fn show_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let host = &self.editor;
        let text = self.toml.read(cx).value();
        match host.profiles.form(&host.name, &text, &host.known) {
            Ok(form) => {
                for (field, value) in [
                    (&self.providers, form.providers.join(", ")),
                    (&self.default_model, form.default_model.clone()),
                    (&self.small_model, form.small_model.clone()),
                ] {
                    field.update(cx, |state, cx| state.set_value(value, window, cx));
                }
                self.form = form;
                self.in_toml = false;
                self.error = None;
            }
            Err(problems) => {
                self.error = Some(errors(problems));
                self.in_toml = true;
            }
        }
        cx.notify();
    }

    fn draft(&self, cx: &App) -> Result<String, String> {
        let text = self.toml.read(cx).value();
        if self.in_toml || self.original.as_ref().is_none_or(|doc| doc.readonly) {
            return Ok(text.to_string());
        }
        let mut form = self.form.clone();
        if form.plugins.iter().any(|name| name == "llm-core") {
            let providers = self.providers.read(cx).value();
            form.providers = providers
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            form.default_model = self.default_model.read(cx).value().trim().to_owned();
        }
        if form.plugins.iter().any(|name| name == "agent-default") {
            form.small_model = self.small_model.read(cx).value().trim().to_owned();
        }
        let host = &self.editor;
        host.profiles
            .edit(&host.name, &text, &host.known, &form)
            .map_err(errors)
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(original) = &self.original else {
            return;
        };
        if self.readonly() || !self.dirty || self.removing.is_some() {
            return;
        }
        let saved = self
            .draft(cx)
            .and_then(|text| (self.editor.save)(original, &text));
        match saved {
            Ok(doc) => self.open(doc, window, cx),
            Err(message) => {
                self.refresh(window, cx);
                self.error = Some(message);
            }
        }
        cx.notify();
    }

    fn tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let buttons = ["General", "TOML"]
            .into_iter()
            .enumerate()
            .map(|(at, title)| {
                let toml = at == 1;
                let show = cx.listener(move |page: &mut Self, _, window, cx| {
                    if page.in_toml == toml || page.removing.is_some() {
                        return;
                    }
                    if toml {
                        match page.draft(cx) {
                            Ok(text) => {
                                page.toml
                                    .update(cx, |state, cx| state.set_value(text, window, cx));
                                page.in_toml = true;
                                page.error = None;
                            }
                            Err(message) => page.error = Some(message),
                        }
                        cx.notify();
                    } else {
                        page.show_form(window, cx);
                    }
                });
                segment(
                    ("profile-tab", at),
                    format!("Profile {title}"),
                    toml == self.in_toml,
                    cx,
                )
                .child(title)
                .disabled(self.removing.is_some())
                .on_click(show)
            })
            .collect::<Vec<_>>();
        segments(cx).children(buttons).into_any_element()
    }

    fn plugin(&self, at: usize, name: &'static str, cx: &mut Context<Self>) -> AnyElement {
        let on = self.form.plugins.iter().any(|plugin| plugin == name);
        let this = cx.weak_entity();
        let switch = Switch::new(("profile-plugin", at))
            .small()
            .checked(on)
            .disabled(self.readonly() || self.removing.is_some())
            .accessibility_label(format!("Enable {name}"))
            .on_click(move |on, _, cx| {
                let _ = this.update(cx, |page, cx| {
                    if page.readonly() {
                        return;
                    }
                    if *on {
                        page.form.plugins.push(name.to_owned());
                    } else {
                        let text = page.toml.read(cx).value();
                        let table = toml::from_str::<toml::Table>(&text).ok();
                        if table
                            .as_ref()
                            .and_then(|table| table.get("plugin"))
                            .and_then(|plugins| plugins.get(name))
                            .is_some()
                        {
                            page.removing = Some(name.to_owned());
                            cx.notify();
                            return;
                        }
                        page.form.plugins.retain(|plugin| plugin != name);
                    }
                    page.changed(cx);
                });
            });
        h_flex()
            .w_full()
            .justify_between()
            .gap(u(8.))
            .px(u(16.))
            .py(u(9.))
            .child(name)
            .child(switch)
            .into_any_element()
    }

    fn general(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut content = v_flex().gap(u(24.));
        let enabled = |name: &str| self.form.plugins.iter().any(|p| p == name);
        let mut rows = Vec::new();
        if enabled("llm-core") {
            rows.extend([
                ("Providers", "Separate names with commas.", &self.providers),
                ("Default model", "Use provider/model.", &self.default_model),
            ]);
        }
        if enabled("agent-default") {
            rows.push(("Small model", "Use provider/model.", &self.small_model));
        }
        if !rows.is_empty() {
            let rows = rows
                .into_iter()
                .map(|(title, about, state)| {
                    let input = field(state, 30.)
                        .readonly(self.readonly())
                        .aria_label(title);
                    settings::row(title, about, div().w(u(280.)).child(input), cx)
                        .into_any_element()
                })
                .collect::<Vec<_>>();
            content =
                content.child(settings::section("Models", None).child(settings::rows(rows, cx)));
        }
        let plugins: Vec<_> = self
            .editor
            .known
            .iter()
            .enumerate()
            .map(|(at, name)| self.plugin(at, name, cx))
            .collect();
        content
            .child(settings::section("Plugins", None).child(settings::rows(plugins, cx)))
            .into_any_element()
    }
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let host = &self.editor;
        let about = match &self.original {
            Some(doc) => format!("{} · {} · {}", doc.name, doc.source, doc.path.display()),
            None => host.name.clone(),
        };
        let mut page = settings::page("Profile", "", "", cx).child(
            div()
                .id("profile-source")
                .role(Role::Label)
                .aria_label(about.clone())
                .child(about),
        );
        let c = colors(cx);
        if let Some(doc) = &self.original {
            if let Some(source) = &self.conflict {
                let why = format!(
                    "The profile changed on disk ({source}). Discard your draft to load it."
                );
                page = page.child(
                    div()
                        .id("profile-conflict")
                        .role(Role::Alert)
                        .aria_label(why.clone())
                        .text_color(c.second)
                        .child(why),
                );
            } else if doc.readonly {
                let why = if doc.source == "Home Manager / Nix" {
                    "Managed by Nix. Edit this profile in Home Manager."
                } else {
                    "This profile is read-only. Edit it at its source."
                };
                page = page.child(
                    div()
                        .id("profile-managed")
                        .role(Role::Status)
                        .aria_label(why)
                        .text_color(c.second)
                        .child(why),
                );
            }
            let mut controls = h_flex()
                .gap(u(8.))
                .child(self.tabs(cx))
                .child(div().flex_1());
            if !doc.readonly {
                if self.dirty {
                    controls = controls.child(
                        div()
                            .id("profile-dirty")
                            .role(Role::Status)
                            .aria_label("Unsaved changes")
                            .text_color(c.second)
                            .child("Unsaved changes"),
                    );
                }
                let discard = cx.listener(|page: &mut Self, _, window, cx| {
                    match page.editor.profiles.document(&page.editor.name) {
                        Ok(doc) => page.open(doc, window, cx),
                        Err(error) => page.error = Some(error.to_string()),
                    }
                    cx.notify();
                });
                let save = cx.listener(|page: &mut Self, _, window, cx| page.save(window, cx));
                controls = controls.child(
                    button("discard-profile", "Discard")
                        .disabled(!self.dirty)
                        .on_click(discard),
                );
                if !self.readonly() {
                    controls = controls.child(
                        button("save-profile", "Save")
                            .primary()
                            .disabled(!self.dirty || self.removing.is_some())
                            .on_click(save),
                    );
                }
            }
            page = page.child(controls);
        }
        let status = self.editor.status.borrow().clone();
        if !status.is_empty() {
            page = page.child(
                div()
                    .id("profile-status")
                    .role(Role::Status)
                    .aria_label(status.clone())
                    .child(status),
            );
        }
        if let Some(error) = self.error.clone() {
            page = page.child(
                div()
                    .id("profile-error")
                    .role(Role::Alert)
                    .aria_label(error.clone())
                    .text_color(c.red)
                    .child(error),
            );
        }
        if self.original.is_none() {
            return page.child(button("retry-profile", "Retry").on_click(cx.listener(
                |page: &mut Self, _, window, cx| {
                    page.refresh(window, cx);
                    cx.notify();
                },
            )));
        }
        if let Some(name) = self.removing.clone() {
            let accept = cx.listener(move |page: &mut Self, _, _, cx| {
                page.form.plugins.retain(|plugin| plugin != &name);
                page.changed(cx);
            });
            let cancel = cx.listener(|page: &mut Self, _, _, cx| {
                page.removing = None;
                cx.notify();
            });
            let message = format!(
                "Disabling {} will delete its local settings when you save.",
                self.removing.as_deref().unwrap_or_default()
            );
            page = page.child(
                h_flex()
                    .gap(u(8.))
                    .child(div().flex_1().child(message))
                    .child(button("keep-settings", "Cancel").on_click(cancel))
                    .child(
                        button("remove-settings", "Disable and remove settings")
                            .danger()
                            .on_click(accept),
                    ),
            );
        }
        if self.in_toml {
            let editor = Editor::new(&self.toml)
                .readonly(self.readonly())
                .aria_label("Profile TOML source")
                .text_size(u(12.))
                .h(u(360.));
            page.child(div().w_full().min_w_0().child(editor))
        } else {
            page.child(self.general(cx))
        }
    }
}
