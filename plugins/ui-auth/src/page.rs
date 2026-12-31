//! The settings page for the providers, their keys and accounts, and the models that
//! the menu of the conversation lists.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use contract_agent::{
    AgentInfo, AgentService, Effort, KeySource, ModelId, ModelInfo, ProviderInfo, Secret,
};
use contract_auth::{AccountInfo, AuthKind, AuthService, ProviderId};
use contract_ui::{ModelChoice, Prefs, UiShell};
use gpui::{
    Anchor, AnyElement, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Role, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::{ActiveTheme as _, Disableable as _, h_flex};
use ui_native_api::look::{
    IconName, ModelMenu, button, colors, field, icon, segment, segments, settings, tick, u,
};
use ui_native_api::on_runtime;

use crate::SignIn;

/// How old the page can be when it is drawn. It is not told when the user opens it.
const FRESH: Duration = Duration::from_secs(2);

/// How many models the page lists before the user asks for all.
const MODELS: usize = 8;

/// What the agent says about its providers.
struct Loaded {
    providers: Vec<ProviderInfo>,
    /// The account of each provider that uses a sign-in. An error is the reason why
    /// nobody knows.
    accounts: HashMap<ProviderId, Result<Option<AccountInfo>, String>>,
    models: Vec<ModelInfo>,
    agents: Vec<AgentInfo>,
}

struct NewKey {
    of: ProviderId,
    text: Entity<InputState>,
    _entered: Subscription,
}

pub struct Accounts {
    plugin: mh_core::Context,
    agent: Arc<dyn AgentService>,
    auth: Arc<dyn AuthService>,
    shell: Arc<dyn UiShell>,
    sign_in: Arc<SignIn>,
    loaded: Option<Loaded>,
    error: Option<String>,
    asked_at: Instant,
    /// The field for a new key, while the user types one.
    new_key: Option<NewKey>,
    /// All models are listed.
    is_whole: bool,
    prefs: Prefs,
    /// What the next new session starts with.
    choice: ModelChoice,
    _load: Task<()>,
    _prefs: Task<()>,
    _choice: Task<()>,
}

impl Accounts {
    pub fn new(
        plugin: mh_core::Context,
        agent: Arc<dyn AgentService>,
        auth: Arc<dyn AuthService>,
        shell: Arc<dyn UiShell>,
        sign_in: Arc<SignIn>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut prefs = shell.prefs();
        let follow = cx.spawn(async move |page, cx| {
            loop {
                let now = prefs.borrow_and_update().clone();
                let set = page.update(cx, |page: &mut Self, cx| {
                    page.prefs = now;
                    cx.notify();
                });
                if set.is_err() || prefs.changed().await.is_err() {
                    return;
                }
            }
        });
        let mut choice = shell.model();
        let follow_choice = cx.spawn(async move |page, cx| {
            loop {
                let now = choice.borrow_and_update().clone();
                let set = page.update(cx, |page: &mut Self, cx| {
                    page.choice = now;
                    cx.notify();
                });
                if set.is_err() || choice.changed().await.is_err() {
                    return;
                }
            }
        });
        let mut page = Self {
            plugin,
            agent,
            auth,
            prefs: shell.prefs().borrow().clone(),
            choice: ModelChoice::default(),
            shell,
            sign_in,
            loaded: None,
            error: None,
            asked_at: Instant::now(),
            new_key: None,
            is_whole: false,
            _load: Task::ready(()),
            _prefs: follow,
            _choice: follow_choice,
        };
        page.load(cx);
        page
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.asked_at = Instant::now();
        let (agent, auth) = (self.agent.clone(), self.auth.clone());
        let loaded = on_runtime(&self.plugin, async move {
            let providers = agent.list_providers().await.map_err(|e| e.to_string())?;
            let models = agent.list_models().await.map_err(|e| e.to_string())?;
            let agents = agent.list_agents().await.unwrap_or_default();
            let mut accounts = HashMap::new();
            for provider in providers.iter().filter(|p| p.auth == AuthKind::Siwc) {
                let account = auth.status(provider.id.clone()).await;
                accounts.insert(provider.id.clone(), account.map_err(|e| e.to_string()));
            }
            Ok::<_, String>(Loaded {
                providers,
                accounts,
                models,
                agents,
            })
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

    /// Does something on the agent, tells the user how it went, and reads the page
    /// again.
    fn run<F>(&mut self, work: F, cx: &mut Context<Self>)
    where
        F: Future<Output = Result<String, String>> + Send + 'static,
    {
        let shell = self.shell.clone();
        let done = on_runtime(&self.plugin, async move {
            match work.await {
                Ok(text) => shell.notify(text),
                Err(error) => shell.notify(format!("That did not work: {error}")),
            }
        });
        self._load = cx.spawn(async move |page, cx| {
            let _ = done.await;
            let _ = page.update(cx, |page: &mut Self, cx| page.load(cx));
        });
    }

    fn set_key(&mut self, provider: ProviderId, key: Option<String>, cx: &mut Context<Self>) {
        let agent = self.agent.clone();
        let said = match key {
            Some(_) => format!("The key of {provider} is saved. The next request uses it."),
            None => format!("The key of {provider} is removed."),
        };
        let key = key.map(Secret::new);
        self.run(
            async move {
                let set = agent.set_api_key(provider, key).await;
                set.map(|()| said).map_err(|e| e.to_string())
            },
            cx,
        );
    }

    /// Shows the field for a new key.
    fn type_key(&mut self, of: ProviderId, window: &mut Window, cx: &mut Context<Self>) {
        let text = cx.new(|cx| {
            let text = InputState::new(window, cx).placeholder("A new key");
            text.masked(true)
        });
        text.update(cx, |text, cx| text.focus(window, cx));
        let entered = cx.subscribe(&text, |page, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                page.save_key(cx);
            }
        });
        self.new_key = Some(NewKey {
            of,
            text,
            _entered: entered,
        });
        cx.notify();
    }

    /// Gives the key to the agent. It does not stay on the screen.
    fn save_key(&mut self, cx: &mut Context<Self>) {
        let Some(new) = self.new_key.take() else {
            return;
        };
        let key = new.text.read(cx).value().trim().to_string();
        match key.is_empty() {
            true => self.new_key = Some(new),
            false => self.set_key(new.of, Some(key), cx),
        }
        cx.notify();
    }

    /// A provider with a key: where the key is, and the way to another one.
    fn key_row(&self, provider: &ProviderInfo, cx: &mut Context<Self>) -> AnyElement {
        let id = provider.id.clone();
        let state = match provider.key {
            KeySource::Env => State::Good("API key from the environment or .env".to_string()),
            KeySource::File => State::Good(format!("API key in the file keys/{id}")),
            KeySource::None => State::Missing("No key. Its models do not answer.".to_string()),
        };
        let new = self.new_key.as_ref().filter(|new| new.of == id);
        if let Some(new) = new {
            let save = cx.listener(|page: &mut Self, _, _, cx| page.save_key(cx));
            let cancel = cx.listener(|page: &mut Self, _, _, cx| {
                page.new_key = None;
                cx.notify();
            });
            let input = field(&new.text, 28.).aria_label(format!("New key of {id}"));
            let save = button("save", "Save").primary().on_click(save);
            let controls = [
                save.accessibility_label(format!("Save the key of {id}")),
                button("cancel", "Cancel").on_click(cancel),
            ];
            let controls = h_flex()
                .gap(u(8.))
                .child(div().w(u(280.)).child(input))
                .children(controls);
            return self.provider(&id, state, controls, cx);
        }
        let of = id.clone();
        let add = cx.listener(move |page: &mut Self, _, window, cx| {
            page.type_key(of.clone(), window, cx);
        });
        let controls = match provider.key {
            // A key from here is not used then.
            KeySource::Env => Vec::new(),
            KeySource::File => {
                let of = id.clone();
                let remove = cx.listener(move |page: &mut Self, _, _, cx| {
                    page.set_key(of.clone(), None, cx);
                });
                let replace = button("replace", "Replace the key").on_click(add);
                let remove = button("remove", "Remove the key").on_click(remove);
                vec![
                    replace.accessibility_label(format!("Replace the key of {id}")),
                    remove.accessibility_label(format!("Remove the key of {id}")),
                ]
            }
            KeySource::None => {
                let add = button("add", "Add an API key").primary().on_click(add);
                vec![add.accessibility_label(format!("Add an API key for {id}"))]
            }
        };
        let controls = h_flex().gap(u(12.)).children(controls);
        self.provider(&id, state, controls, cx)
    }

    /// A provider with a sign-in: who is signed in, and the way in or out.
    fn account_row(&self, provider: &ProviderInfo, cx: &mut Context<Self>) -> AnyElement {
        let id = provider.id.clone();
        let account = self.loaded.as_ref().and_then(|l| l.accounts.get(&id));
        let state = match account.cloned() {
            Some(Ok(Some(account))) if !account.signed_out => State::Good(match account.email {
                Some(email) => format!("Signed in with ChatGPT as {email}"),
                None => "Signed in with ChatGPT".to_string(),
            }),
            Some(Ok(Some(_))) => State::Missing("The sign-in is not valid any more.".to_string()),
            Some(Ok(None)) | None => State::Missing("Nobody is signed in.".to_string()),
            Some(Err(error)) => State::Missing(format!("Nobody knows: {error}")),
        };
        let control = match state {
            State::Good(_) => {
                let (auth, of) = (self.auth.clone(), id.clone());
                let out = cx.listener(move |page: &mut Self, _, _, cx| {
                    let (auth, of) = (auth.clone(), of.clone());
                    page.run(
                        async move {
                            let out = auth.logout(of.clone()).await;
                            out.map(|()| format!("Signed out of {of}."))
                                .map_err(|e| e.to_string())
                        },
                        cx,
                    );
                });
                let out = button("sign-out", "Sign out").on_click(out);
                out.accessibility_label(format!("Sign out of {id}"))
            }
            State::Missing(_) => {
                let sign_in = self.sign_in.clone();
                let start = cx.listener(move |page: &mut Self, _, _, cx| {
                    let sign_in = sign_in.clone();
                    page.run(
                        async move {
                            let done = sign_in.run().await?;
                            Ok(done.unwrap_or_else(|| "Signed in.".to_string()))
                        },
                        cx,
                    );
                });
                let start = button("sign-in", "Sign in with ChatGPT").on_click(start);
                let start = start.primary();
                start.accessibility_label(format!("Sign in to {id}"))
            }
        };
        self.provider(&id, state, control, cx)
    }

    fn provider(
        &self,
        id: &ProviderId,
        state: State,
        controls: impl IntoElement,
        cx: &Context<Self>,
    ) -> AnyElement {
        let c = colors(cx);
        let (sign, color, state) = match state {
            State::Good(text) => {
                let sign = icon(IconName::Check, 12.).text_color(c.green);
                (Some(sign), c.second, text)
            }
            State::Missing(text) => (None, c.amber_text, text),
        };
        let about = h_flex()
            .gap(u(6.))
            .text_color(color)
            .children(sign)
            .child(div().min_w_0().truncate().child(state.clone()));
        let name = div().font_weight(FontWeight::SEMIBOLD).child(name(id));
        settings::row(name, about, controls, cx)
            .id(gpui::SharedString::from(format!("provider-{id}")))
            .role(Role::Group)
            .aria_label(format!("Provider {id}: {state}"))
            .min_h(u(72.))
            .into_any_element()
    }

    /// The model of the next new session, and how much it thinks. The conversation has
    /// the same choice below its text.
    fn choice(&self, cx: &mut Context<Self>) -> AnyElement {
        let models = self
            .loaded
            .as_ref()
            .map_or(&[][..], |l| l.models.as_slice());
        let now = &self.choice;
        let current: Option<ModelId> =
            now.model
                .as_deref()
                .and_then(|id| id.parse().ok())
                .or_else(|| {
                    let agents = &self.loaded.as_ref()?.agents;
                    let find = |id| agents.iter().find(|agent| agent.id.as_str() == id);
                    now.agent
                        .as_deref()
                        .and_then(find)
                        .or_else(|| find("default"))?
                        .model
                        .clone()
                });
        let name = current
            .as_ref()
            .map_or_else(|| "Choose model".to_string(), ModelId::to_string);
        let text = div()
            .id("chosen-model")
            .role(Role::Label)
            .aria_label(name.clone())
            .max_w(u(300.))
            .truncate()
            .child(name);
        let shown = h_flex()
            .gap(u(8.))
            .text_size(u(12.))
            .font_family(cx.theme().mono_font_family.clone())
            .child(text)
            .child(icon(IconName::ChevronDown, 12.));
        let hidden = &self.prefs.models.hidden;
        let is_shown =
            |id: &ModelId| Some(id) == current.as_ref() || !hidden.contains(&id.to_string());
        let ids = models
            .iter()
            .filter(|info| is_shown(&info.id))
            .map(|info| info.id.clone())
            .collect();
        let shell = self.shell.clone();
        let trigger = Button::new("default-model")
            .h(u(30.))
            .px(u(10.))
            .bg(colors(cx).ground)
            .accessibility_label("Choose the default model")
            // A menu keeps the items that it opens with, so it waits for them.
            .disabled(self.loaded.is_none() && self.error.is_none())
            .child(shown);
        let info = models
            .iter()
            .find(|info| Some(&info.id) == current.as_ref());
        let wanted = now.effort.clone().map(Effort);
        let level = info.and_then(|info| info.preferred_effort(wanted.as_ref()));
        let agent = now.agent.clone();
        let with_effort: Vec<_> = models
            .iter()
            .filter(|info| {
                wanted
                    .as_ref()
                    .is_some_and(|effort| info.efforts.contains(effort))
            })
            .map(|info| info.id.clone())
            .collect();
        let keep = now.effort.clone();
        let menu = ModelMenu {
            models: ids,
            recent: Vec::new(),
            current,
        }
        .popover(trigger, Anchor::BottomRight, move |model, _| {
            shell.set_model(ModelChoice {
                agent: agent.clone(),
                model: Some(model.to_string()),
                effort: keep.clone().filter(|_| with_effort.contains(&model)),
            });
        });
        let mut rows = vec![
            settings::row(
                "Default model",
                "New sessions start with it. The window keeps your last choice.",
                menu,
                cx,
            )
            .into_any_element(),
        ];
        if let Some(info) = info.filter(|info| !info.efforts.is_empty()) {
            let levels = info.efforts.iter().enumerate().map(|(at, effort)| {
                let title = capital(&effort.0);
                let value = effort.0.clone();
                let choose = cx.listener(move |page: &mut Self, _, _, _| {
                    page.shell.set_model(ModelChoice {
                        effort: Some(value.clone()),
                        ..page.choice.clone()
                    });
                });
                let label = format!("{title} reasoning effort");
                let part = segment(("effort", at), label, Some(effort) == level, cx);
                part.child(div().text_size(u(12.)).child(title))
                    .on_click(choose)
            });
            let levels = segments(cx).children(levels);
            rows.push(
                settings::row(
                    "Reasoning effort",
                    "The level new sessions start with.",
                    levels,
                    cx,
                )
                .into_any_element(),
            );
        }
        settings::rows(rows, cx).into_any_element()
    }

    /// One model, and whether the menu of the conversation lists it. All of the row is
    /// one control.
    fn model(&self, at: usize, model: &ModelInfo, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let name = model.id.to_string();
        let is_listed = !self.prefs.models.hidden.contains(&name);
        let of = name.clone();
        let toggle = cx.listener(move |page: &mut Self, _, _, _| {
            let mut prefs = page.shell.prefs().borrow().clone();
            prefs.models.hidden.retain(|other| *other != of);
            if is_listed {
                prefs.models.hidden.push(of.clone());
            }
            page.shell.set_prefs(prefs);
        });
        let content = h_flex()
            .w_full()
            .min_w_0()
            .gap(u(10.))
            .text_size(u(12.))
            .child(tick(is_listed, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(cx.theme().mono_font_family.clone())
                    .child(name.clone()),
            )
            .child(div().text_color(c.second).child(self.what(model)));
        let row = Button::new(("model", at))
            .ghost()
            .role(Role::CheckBox)
            .toggled(is_listed)
            .accessibility_label(format!("List {name} in the menu"))
            .w_full()
            .h(u(34.))
            .px(u(13.))
            .child(content)
            .on_click(toggle);
        div().p(u(2.)).child(row).into_any_element()
    }

    /// How the provider of a model is paid, and what the model can do.
    fn what(&self, model: &ModelInfo) -> String {
        let providers = self.loaded.iter().flat_map(|loaded| &loaded.providers);
        let mut of = providers.filter(|provider| provider.id == model.id.provider);
        let mut parts = Vec::new();
        parts.extend(of.next().map(|provider| match provider.auth {
            AuthKind::ApiKey => "API key".to_string(),
            AuthKind::Siwc => "ChatGPT plan".to_string(),
        }));
        parts.extend(model.context_window.map(size));
        parts.extend((!model.efforts.is_empty()).then(|| "effort".to_string()));
        parts.extend(
            (model.images.as_ref().is_some_and(|types| !types.is_empty()))
                .then(|| "images".to_string()),
        );
        parts.join(" \u{b7} ")
    }
}

/// A word with a large first letter.
fn capital(word: &str) -> String {
    let mut letters = word.chars();
    let first = letters.next().map(|first| first.to_uppercase().to_string());
    format!("{}{}", first.unwrap_or_default(), letters.as_str())
}

/// Whether a provider can be used, and a text about it.
enum State {
    Good(String),
    Missing(String),
}

/// The name of a provider for a person. A provider of the profile has the name that it
/// has there.
fn name(id: &ProviderId) -> String {
    match id.to_string().as_str() {
        "openai" => "OpenAI".to_string(),
        "anthropic" => "Anthropic".to_string(),
        "opencode-zen" => "OpenCode Zen".to_string(),
        "opencode-go" => "OpenCode Go".to_string(),
        other => other.to_string(),
    }
}

/// How much a model reads at once, like `200k context`.
fn size(tokens: u64) -> String {
    match tokens {
        0..1000 => format!("{tokens} context"),
        1000..1_000_000 => format!("{}k context", tokens / 1000),
        _ => {
            let millions = format!("{:.1}", tokens as f64 / 1e6);
            format!("{}M context", millions.trim_end_matches(".0"))
        }
    }
}

impl Render for Accounts {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.asked_at.elapsed() > FRESH {
            self.load(cx);
        }
        let providers = self.loaded.as_ref().map(|l| l.providers.clone());
        let mut rows = Vec::new();
        for provider in providers.iter().flatten() {
            rows.push(match provider.auth {
                AuthKind::ApiKey => self.key_row(provider, cx),
                AuthKind::Siwc => self.account_row(provider, cx),
            });
        }
        let models = self.loaded.as_ref().map(|l| l.models.clone());
        let models = models.unwrap_or_default();
        let count = match self.is_whole {
            true => models.len(),
            false => models.len().min(MODELS),
        };
        let mut listed = Vec::new();
        for (at, model) in models[..count].iter().enumerate() {
            listed.push(self.model(at, model, cx));
        }
        if rows.is_empty() && self.error.is_none() {
            let text = match providers {
                Some(_) => "The profile of the agent has no provider.",
                None => "Asking the agent",
            };
            rows.push(settings::empty_row(text, cx));
        }
        if listed.is_empty() && self.loaded.is_some() {
            listed.push(settings::empty_row("No provider lists a model.", cx));
        }
        let more = (models.len() > MODELS).then(|| {
            let text = match self.is_whole {
                true => "Show fewer".to_string(),
                false => format!("Show all {}", models.len()),
            };
            let show = cx.listener(|page: &mut Self, _, _, cx| {
                page.is_whole = !page.is_whole;
                cx.notify();
            });
            let more = settings::link("more", text, cx);
            more.on_click(show).into_any_element()
        });
        let error = self.error.clone().map(|error| {
            let line = div()
                .id("error")
                .role(Role::Alert)
                .aria_label(error.clone());
            line.text_color(colors(cx).red).child(error)
        });
        let providers = (!rows.is_empty()).then(|| {
            let section = settings::section("Providers", None);
            section.child(settings::rows(rows, cx))
        });
        let models = (!listed.is_empty()).then(|| {
            let section = settings::section("Models in the picker", more);
            section.child(settings::rows(listed, cx))
        });
        settings::page(
            "Models and accounts",
            "Keys and sign-ins stay on the machine that runs the agent. This page shows the \
             machine that the window is connected to.",
            &self.shell.machine(),
            cx,
        )
        .children(error)
        .child(self.choice(cx))
        .children(providers)
        .children(models)
    }
}
