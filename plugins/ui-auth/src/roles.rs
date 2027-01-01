//! The settings page for the roles in `agents/` of the config directory. A role of a
//! project is a file in `.mh/agents/` of the repository, and is not on this page.

use std::sync::Arc;
use std::time::{Duration, Instant};

use contract_agent::{AgentId, AgentService, ModelId, ModelInfo, RoleInfo, RoleTool, Roles};
use contract_ui::UiShell;
use gpui::{
    Anchor, AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Role, StatefulInteractiveElement as _, Styled as _, Task, Window,
    div,
};
use gpui_component::ActiveTheme as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{InputState, Textarea, TextareaState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::{Disableable as _, h_flex, v_flex};
use ui_native_api::look::{
    IconName, button, colors, field, icon, segment, segments, settings, tick, u,
};
use ui_native_api::on_runtime;

/// How old the page can be when it is drawn. It is not told when the user opens it.
const FRESH: Duration = Duration::from_secs(2);

/// What the agent says about the roles of the config directory.
struct Loaded {
    roles: Roles,
    models: Vec<ModelInfo>,
}

/// The form of a new or an edited role.
struct Form {
    /// The role that is edited. `None` for a new one.
    original: Option<AgentId>,
    id: Entity<InputState>,
    description: Entity<InputState>,
    prompt: Entity<TextareaState>,
    /// `None` is every tool.
    tools: Option<Vec<String>>,
    /// `None` is the model of the session that gives the task.
    model: Option<ModelId>,
    error: Option<String>,
    saving: bool,
}

pub struct RolesPage {
    plugin: mh_core::Context,
    agent: Arc<dyn AgentService>,
    shell: Arc<dyn UiShell>,
    loaded: Option<Loaded>,
    error: Option<String>,
    asked_at: Instant,
    form: Option<Form>,
    /// The role that the user is asked about once more.
    removing: Option<AgentId>,
    _load: Task<()>,
}

impl RolesPage {
    pub fn new(
        plugin: mh_core::Context,
        agent: Arc<dyn AgentService>,
        shell: Arc<dyn UiShell>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut page = Self {
            plugin,
            agent,
            shell,
            loaded: None,
            error: None,
            asked_at: Instant::now(),
            form: None,
            removing: None,
            _load: Task::ready(()),
        };
        page.load(cx);
        page
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.asked_at = Instant::now();
        let agent = self.agent.clone();
        let loaded = on_runtime(&self.plugin, async move {
            let roles = agent.list_roles().await.map_err(|e| e.to_string())?;
            let models = agent.list_models().await.unwrap_or_default();
            Ok::<_, String>(Loaded { roles, models })
        });
        self._load = cx.spawn(async move |page, cx| {
            let Ok(loaded) = loaded.await else {
                return;
            };
            let _ = page.update(cx, |page: &mut Self, cx| {
                match loaded {
                    Ok(loaded) => (page.loaded, page.error) = (Some(loaded), None),
                    Err(error) => page.error = Some(error),
                }
                cx.notify();
            });
        });
    }

    /// Opens the form of a new role, or of one that is there.
    fn open(&mut self, role: Option<RoleInfo>, window: &mut Window, cx: &mut Context<Self>) {
        let mut text = |value: &str, hint: &'static str| {
            let value = value.to_string();
            cx.new(|cx| {
                let mut input = InputState::new(window, cx).placeholder(hint);
                input.set_value(value, window, cx);
                input
            })
        };
        let (id, description) = match &role {
            Some(role) => (
                text(role.id.as_str(), "reviewer"),
                text(&role.description, "What this role is for"),
            ),
            None => (text("", "reviewer"), text("", "What this role is for")),
        };
        let prompt_text = role
            .as_ref()
            .map(|role| role.prompt.clone())
            .unwrap_or_default();
        let prompt = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx);
            input.set_value(prompt_text, window, cx);
            input
        });
        self.error = None;
        self.form = Some(Form {
            original: role.as_ref().map(|role| role.id.clone()),
            id,
            description,
            prompt,
            tools: role.as_ref().and_then(|role| role.tools.clone()),
            model: role.and_then(|role| role.model),
            error: None,
            saving: false,
        });
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.form = None;
        self.error = None;
        cx.notify();
    }

    fn set_form_model(&mut self, model: Option<ModelId>, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.form {
            form.model = model;
            form.error = None;
        }
        cx.notify();
    }

    fn all_tools(&mut self, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.form {
            form.tools = None;
            form.error = None;
        }
        cx.notify();
    }

    fn choose_tools(&mut self, cx: &mut Context<Self>) {
        let known: Vec<String> = self
            .loaded
            .as_ref()
            .map(|loaded| {
                loaded
                    .roles
                    .tools
                    .iter()
                    .map(|tool| tool.name.clone())
                    .collect()
            })
            .unwrap_or_default();
        if let Some(form) = &mut self.form
            && form.tools.is_none()
        {
            form.tools = Some(known);
            form.error = None;
        }
        cx.notify();
    }

    fn toggle_tool(&mut self, name: &str, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.form
            && let Some(tools) = &mut form.tools
        {
            match tools.iter().position(|other| other == name) {
                Some(at) => drop(tools.remove(at)),
                None => tools.push(name.to_string()),
            }
            form.error = None;
        }
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.form else {
            return;
        };
        if form.saving {
            return;
        }
        let id = match &form.original {
            Some(id) => id.clone(),
            None => AgentId::new(form.id.read(cx).value().trim()),
        };
        let role = RoleInfo {
            id,
            description: form.description.read(cx).value().trim().to_string(),
            model: form.model.clone(),
            tools: form.tools.clone(),
            prompt: form.prompt.read(cx).value().trim().to_string(),
        };
        if let Some(form) = &mut self.form {
            form.saving = true;
            form.error = None;
        }
        let agent = self.agent.clone();
        let saved = on_runtime(&self.plugin, async move { agent.save_role(role).await });
        cx.spawn(async move |page, cx| {
            let Ok(saved) = saved.await else {
                return;
            };
            let _ = page.update(cx, |page: &mut Self, cx| {
                match saved {
                    Ok(()) => {
                        page.form = None;
                        page.error = None;
                        page.load(cx);
                    }
                    Err(error) => {
                        if let Some(form) = &mut page.form {
                            form.saving = false;
                            form.error = Some(error.to_string());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn remove(&mut self, id: AgentId, cx: &mut Context<Self>) {
        self.removing = None;
        let agent = self.agent.clone();
        let deleted = on_runtime(&self.plugin, async move { agent.delete_role(id).await });
        cx.spawn(async move |page, cx| {
            let Ok(deleted) = deleted.await else {
                return;
            };
            let _ = page.update(cx, |page: &mut Self, cx| {
                match deleted {
                    Ok(()) => {
                        page.error = None;
                        page.load(cx);
                    }
                    Err(error) => page.error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The tools that the form lists: the ones of the agent, and names that are in the
    /// role but are not a tool of this agent.
    fn tools_of(&self, form: &Form) -> Vec<RoleTool> {
        let mut tools = self
            .loaded
            .as_ref()
            .map(|loaded| loaded.roles.tools.clone())
            .unwrap_or_default();
        if let Some(chosen) = &form.tools {
            for name in chosen {
                if !tools.iter().any(|tool| &tool.name == name) {
                    tools.push(RoleTool {
                        name: name.clone(),
                        description: "This agent has no such tool.".to_string(),
                    });
                }
            }
        }
        tools
    }

    /// How a role looks in the list: its model, and its tools.
    fn summary(role: &RoleInfo) -> String {
        let model = match &role.model {
            Some(model) => model.to_string(),
            None => "the model of the session".to_string(),
        };
        let tools = match &role.tools {
            None => "all tools".to_string(),
            Some(names) => names.join(", "),
        };
        format!("{model} \u{b7} {tools}")
    }

    fn row(&self, at: usize, role: &RoleInfo, cx: &mut Context<Self>) -> AnyElement {
        let id = role.id.clone();
        let about = div().truncate().child(format!(
            "{} \u{b7} {}",
            role.description,
            Self::summary(role)
        ));
        let controls = if self.removing.as_ref() == Some(&id) {
            let gone = id.clone();
            let remove =
                cx.listener(move |page: &mut Self, _, _, cx| page.remove(gone.clone(), cx));
            let keep = cx.listener(|page: &mut Self, _, _, cx| {
                page.removing = None;
                cx.notify();
            });
            let yes = button(("remove-for-good", at), "Remove").danger();
            let yes = yes.accessibility_label(format!("Remove {id} for good"));
            let no = button(("keep", at), "Keep");
            let no = no.accessibility_label(format!("Keep {id}"));
            vec![yes.on_click(remove), no.on_click(keep)]
        } else {
            let asked = id.clone();
            let ask = cx.listener(move |page: &mut Self, _, _, cx| {
                page.removing = Some(asked.clone());
                cx.notify();
            });
            let edit = {
                let role = role.clone();
                let edit = cx.listener(move |page: &mut Self, _, window, cx| {
                    page.open(Some(role.clone()), window, cx);
                });
                button(("edit", at), "Edit").on_click(edit)
            };
            let edit = edit.accessibility_label(format!("Edit {id}"));
            let remove = button(("remove", at), "Remove").on_click(ask);
            let remove = remove.accessibility_label(format!("Remove {id}"));
            vec![edit, remove]
        };
        let control = h_flex().gap(u(8.)).children(controls);
        settings::row(gpui::SharedString::from(id.to_string()), about, control, cx)
            .id(("role", at))
            .role(Role::Group)
            .aria_label(format!("Role {id}"))
            .into_any_element()
    }

    fn model_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(form) = &self.form else {
            return div().into_any_element();
        };
        let current = form.model.clone();
        let models = self
            .loaded
            .as_ref()
            .map(|loaded| loaded.models.clone())
            .unwrap_or_default();
        let shown = div().max_w(u(260.)).truncate().child(match &current {
            Some(model) => model.to_string(),
            None => "The model of the session".to_string(),
        });
        let label = match &current {
            Some(model) => format!("Model of the role: {model}"),
            None => "Model of the role: the model of the session".to_string(),
        };
        let arrow = icon(IconName::ChevronDown, 12.).text_color(colors(cx).muted);
        let button = Button::new("role-model")
            .h(u(28.))
            .px(u(10.))
            .accessibility_label(label)
            .child(h_flex().gap(u(6.)).child(shown).child(arrow));
        let page = cx.weak_entity();
        let menu = button.dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, _, _| {
            let none_page = page.clone();
            let item = PopupMenuItem::new("The model of the session").checked(current.is_none());
            menu = menu.item(item.on_click(move |_, _, cx| {
                let _ = none_page.update(cx, |page: &mut Self, cx| page.set_form_model(None, cx));
            }));
            for model in &models {
                let page = page.clone();
                let id = model.id.clone();
                let checked = current.as_ref() == Some(&model.id);
                let item = PopupMenuItem::new(model.id.to_string()).checked(checked);
                menu = menu.item(item.on_click(move |_, _, cx| {
                    let id = id.clone();
                    let _ =
                        page.update(cx, |page: &mut Self, cx| page.set_form_model(Some(id), cx));
                }));
            }
            menu
        });
        menu.into_any_element()
    }

    fn tool_row(
        &self,
        at: usize,
        tool: &RoleTool,
        is_on: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = colors(cx);
        let name = tool.name.clone();
        let toggle = cx.listener(move |page: &mut Self, _, _, cx| page.toggle_tool(&name, cx));
        let content = h_flex()
            .w_full()
            .min_w_0()
            .gap(u(10.))
            .text_size(u(12.))
            .child(tick(is_on, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(cx.theme().mono_font_family.clone())
                    .child(tool.name.clone()),
            )
            .child(
                div()
                    .text_color(c.second)
                    .truncate()
                    .child(tool.description.clone()),
            );
        let row = Button::new(("role-tool", at))
            .ghost()
            .role(Role::CheckBox)
            .toggled(is_on)
            .accessibility_label(format!("Use the tool {}", tool.name))
            .w_full()
            .h(u(32.))
            .px(u(13.))
            .child(content)
            .on_click(toggle);
        div().p(u(2.)).child(row).into_any_element()
    }

    fn form_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(form) = &self.form else {
            return Vec::new();
        };
        let mut rows = Vec::new();
        match &form.original {
            Some(id) => rows.push(
                settings::row(
                    "Id",
                    "The name of its file. Another session names it in `task`.",
                    div()
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(id.to_string()),
                    cx,
                )
                .into_any_element(),
            ),
            None => rows.push(
                settings::row(
                    "Id",
                    "The name of its file. Another session names it in `task`.",
                    div()
                        .w(u(280.))
                        .child(field(&form.id, 28.).aria_label("Id of the role")),
                    cx,
                )
                .into_any_element(),
            ),
        }
        rows.push(
            settings::row(
                "Description",
                "What the role is for. A session reads it before it gives a task.",
                div()
                    .w(u(420.))
                    .child(field(&form.description, 28.).aria_label("Description of the role")),
                cx,
            )
            .into_any_element(),
        );
        rows.push(
            settings::row(
                "Model",
                "Without one, the role uses the model of the session that gives the task.",
                self.model_menu(cx),
                cx,
            )
            .into_any_element(),
        );
        rows.push(
            settings::row(
                "Tools",
                "The tools that the role can use. Without them it can do nothing.",
                self.tools_choice(cx),
                cx,
            )
            .into_any_element(),
        );
        let is_all = form.tools.is_none();
        if !is_all {
            let tools = self.tools_of(form);
            let chosen = form.tools.as_deref().unwrap_or(&[]);
            let tool_rows: Vec<AnyElement> = tools
                .iter()
                .enumerate()
                .map(|(index, tool)| {
                    let is_on = chosen.iter().any(|name| name == &tool.name);
                    self.tool_row(index, tool, is_on, cx)
                })
                .collect();
            if !tool_rows.is_empty() {
                rows.push(
                    div()
                        .pl(u(13.))
                        .child(settings::rows(tool_rows, cx))
                        .into_any_element(),
                );
            }
        }
        let prompt = Textarea::new(&form.prompt)
            .aria_label("Prompt of the role")
            .bordered(true)
            .h(u(180.));
        rows.push(
            v_flex()
                .w_full()
                .gap(u(8.))
                .child(div().child("Prompt"))
                .child(
                    div()
                        .text_size(u(12.))
                        .text_color(colors(cx).second)
                        .child("What the role is told to do. It is the system prompt of the role."),
                )
                .child(prompt)
                .into_any_element(),
        );
        rows
    }

    fn tools_choice(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(form) = &self.form else {
            return div().into_any_element();
        };
        let is_all = form.tools.is_none();
        let all = cx.listener(|page: &mut Self, _, _, cx| page.all_tools(cx));
        let choose = cx.listener(|page: &mut Self, _, _, cx| page.choose_tools(cx));
        let label = |text: &'static str| div().text_size(u(12.)).child(text);
        let all = segment("role-tools-all", "All tools", is_all, cx)
            .child(label("All tools"))
            .on_click(all);
        let choose = segment("role-tools-choose", "Choose tools", !is_all, cx)
            .child(label("Choose tools"))
            .on_click(choose);
        segments(cx).children([all, choose]).into_any_element()
    }
}

impl Render for RolesPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.asked_at.elapsed() > FRESH && self.form.is_none() {
            self.load(cx);
        }
        let error = self.error.clone().map(|error| {
            let line = div()
                .id("error")
                .role(Role::Alert)
                .aria_label(error.clone());
            line.text_color(colors(cx).red).child(error)
        });
        let machine = self.shell.machine();
        if self.form.is_some() {
            let form_error = self
                .form
                .as_ref()
                .and_then(|form| form.error.clone())
                .map(|error| {
                    let line = div()
                        .id("form-error")
                        .role(Role::Alert)
                        .aria_label(error.clone());
                    line.text_size(u(12.))
                        .text_color(colors(cx).red)
                        .child(error)
                });
            let saving = self.form.as_ref().is_some_and(|form| form.saving);
            let save = cx.listener(|page: &mut Self, _, _, cx| page.save(cx));
            let cancel = cx.listener(|page: &mut Self, _, _, cx| page.close(cx));
            let save = button("save-role", "Save").primary().on_click(save);
            let save = save.disabled(saving).accessibility_label("Save role");
            let cancel = button("cancel-role", "Cancel")
                .on_click(cancel)
                .accessibility_label("Cancel");
            let rows = self.form_rows(cx);
            let title = match self.form.as_ref().and_then(|form| form.original.as_ref()) {
                Some(id) => format!("Edit {id}"),
                None => "New role".to_string(),
            };
            let mut page = settings::page(
                title,
                "A role is a markdown file in `agents/` of the config directory of the agent.",
                &machine,
                cx,
            )
            .child(settings::rows(rows, cx))
            .children(form_error)
            .child(h_flex().gap(u(8.)).child(save).child(cancel));
            if let Some(error) = error {
                page = page.child(error);
            }
            return page;
        }
        let roles = self
            .loaded
            .as_ref()
            .map(|loaded| loaded.roles.roles.clone())
            .unwrap_or_default();
        let problems: Vec<AnyElement> = self
            .loaded
            .as_ref()
            .map(|loaded| {
                loaded
                    .roles
                    .problems
                    .iter()
                    .map(|problem| {
                        settings::row(
                            gpui::SharedString::from(problem.file.clone()),
                            problem.problem.clone(),
                            div(),
                            cx,
                        )
                        .into_any_element()
                    })
                    .collect()
            })
            .unwrap_or_default();
        let rows: Vec<AnyElement> = roles
            .iter()
            .enumerate()
            .map(|(at, role)| self.row(at, role, cx))
            .collect();
        let new = cx.listener(|page: &mut Self, _, window, cx| page.open(None, window, cx));
        let new = button("new-role", "New role").primary().on_click(new);
        let new = new.accessibility_label("New role");
        let about = "The agents that a session can give a task to. Each one is a markdown \
                     file with `+++` TOML frontmatter: description, model and tools. A \
                     repository can add more in `.mh/agents/`; those are files only.";
        let mut page = settings::page("Roles", "What a session can give a task to.", &machine, cx)
            .children(error)
            .child(div().text_color(colors(cx).second).child(about))
            .child(h_flex().gap(u(8.)).child(new));
        match roles.is_empty() {
            true => {
                page = page.child(settings::rows(
                    [settings::empty_row("No role in agents/ yet.", cx)],
                    cx,
                ));
            }
            false => {
                page = page.child(settings::section("Roles", None).child(settings::rows(rows, cx)));
            }
        }
        if !problems.is_empty() {
            page = page.child(
                settings::section("Files that cannot be used", None)
                    .child(settings::rows(problems, cx)),
            );
        }
        page
    }
}
