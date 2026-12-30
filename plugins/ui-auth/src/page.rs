//! The settings page for the providers, their keys and accounts, and the models that
//! the menu of the conversation lists.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use contract_agent::{AgentService, KeySource, ModelInfo, ProviderInfo, Secret};
use contract_auth::{AccountInfo, AuthKind, AuthService, ProviderId};
use contract_ui::{Prefs, UiShell};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Role, StatefulInteractiveElement as _, Styled as _, Task, Window,
    div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::switch::Switch;
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use ui_native_api::on_runtime;

use crate::SignIn;

/// How old the page can be when it is drawn. It is not told when the user opens it.
const FRESH: Duration = Duration::from_secs(2);

/// What the agent says about its providers.
struct Loaded {
    providers: Vec<ProviderInfo>,
    /// The account of each provider that uses a sign-in. An error is the reason why
    /// nobody knows.
    accounts: HashMap<ProviderId, Result<Option<AccountInfo>, String>>,
    models: Vec<ModelInfo>,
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
    /// The fields for new keys.
    keys: HashMap<ProviderId, Entity<InputState>>,
    prefs: Prefs,
    _load: Task<()>,
    _prefs: Task<()>,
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
        let mut page = Self {
            plugin,
            agent,
            auth,
            prefs: shell.prefs().borrow().clone(),
            shell,
            sign_in,
            loaded: None,
            error: None,
            asked_at: Instant::now(),
            keys: HashMap::new(),
            _load: Task::ready(()),
            _prefs: follow,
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
            let mut accounts = HashMap::new();
            for provider in providers.iter().filter(|p| p.auth == AuthKind::Siwc) {
                let account = auth.status(provider.id.clone()).await;
                accounts.insert(provider.id.clone(), account.map_err(|e| e.to_string()));
            }
            Ok::<_, String>(Loaded {
                providers,
                accounts,
                models,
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

    /// A provider with a key: where the key is, and the field for another one.
    fn key_row(
        &mut self,
        provider: &ProviderInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = provider.id.clone();
        let state = match provider.key {
            KeySource::Env => "Uses the key in the environment. A key from here is not used.",
            KeySource::File => "Has a key.",
            KeySource::None => "Has no key.",
        };
        let input = self.keys.entry(id.clone()).or_insert_with(|| {
            cx.new(|cx| {
                let input = InputState::new(window, cx).placeholder("A new key");
                input.masked(true)
            })
        });
        let input = input.clone();
        let save = {
            let (id, input) = (id.clone(), input.clone());
            cx.listener(move |page: &mut Self, _, window, cx| {
                let key = input.read(cx).value().trim().to_string();
                if key.is_empty() {
                    return;
                }
                // The key does not stay on the screen.
                input.update(cx, |input, cx| input.set_value("", window, cx));
                page.set_key(id.clone(), Some(key), cx);
            })
        };
        let remove = (provider.key == KeySource::File).then(|| {
            let of = id.clone();
            let remove = cx.listener(move |page: &mut Self, _, _, cx| {
                page.set_key(of.clone(), None, cx);
            });
            let button = Button::new(("remove", self.keys.len()))
                .label("Remove")
                .ghost()
                .small();
            let button = button.accessibility_label(format!("Remove the key of {id}"));
            button.on_click(remove)
        });
        let button = Button::new(("save", self.keys.len()))
            .label("Save")
            .outline()
            .small();
        let button = button.accessibility_label(format!("Save the key of {id}"));
        self.provider(
            &id,
            state.to_string(),
            h_flex()
                .gap_1()
                .child(
                    div().w(px(240.)).child(
                        Input::new(&input)
                            .small()
                            .aria_label(format!("New key of {id}")),
                    ),
                )
                .child(button.on_click(save))
                .children(remove),
            cx,
        )
    }

    /// A provider with a sign-in: who is signed in, and the way in or out.
    fn account_row(&mut self, provider: &ProviderInfo, cx: &mut Context<Self>) -> AnyElement {
        let id = provider.id.clone();
        let account = self
            .loaded
            .as_ref()
            .and_then(|l| l.accounts.get(&id).cloned());
        let (state, is_in) = match account {
            Some(Ok(Some(account))) if !account.signed_out => {
                let who = account.email.unwrap_or_else(|| "an account".to_string());
                (format!("Signed in as {who}."), true)
            }
            Some(Ok(Some(_))) => ("The sign-in is not valid any more.".to_string(), false),
            Some(Ok(None)) | None => ("Nobody is signed in.".to_string(), false),
            Some(Err(error)) => (format!("Nobody knows: {error}"), false),
        };
        let button = match is_in {
            true => {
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
                let button = Button::new("sign-out").label("Sign out").outline().small();
                button
                    .accessibility_label(format!("Sign out of {id}"))
                    .on_click(out)
            }
            false => {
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
                let button = Button::new("sign-in").label("Sign in").outline().small();
                let button = button.accessibility_label(format!("Sign in to {id}"));
                button.on_click(start)
            }
        };
        self.provider(&id, state, button, cx)
    }

    fn provider(
        &self,
        id: &ProviderId,
        state: String,
        controls: impl IntoElement,
        cx: &Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let name = id.to_string();
        h_flex()
            .id(gpui::SharedString::from(format!("provider-{name}")))
            .role(Role::Group)
            .aria_label(format!("Provider {name}: {state}"))
            .w_full()
            .gap_4()
            .justify_between()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(name)
                    .child(div().text_sm().text_color(muted).child(state)),
            )
            .child(div().flex_none().child(controls))
            .into_any_element()
    }

    /// One model, and whether the menu of the conversation lists it.
    fn model(&self, at: usize, model: &ModelInfo, cx: &mut Context<Self>) -> AnyElement {
        let name = model.id.to_string();
        let is_listed = !self.prefs.models.hidden.contains(&name);
        let this = cx.weak_entity();
        let of = name.clone();
        let toggle = Switch::new(("model", at))
            .checked(is_listed)
            .accessibility_label(format!("List {name} in the menu"))
            .on_click(move |listed, _, cx| {
                let (listed, of) = (*listed, of.clone());
                let _ = this.update(cx, |page: &mut Self, _| {
                    let mut prefs = page.shell.prefs().borrow().clone();
                    prefs.models.hidden.retain(|other| *other != of);
                    if !listed {
                        prefs.models.hidden.push(of);
                    }
                    page.shell.set_prefs(prefs);
                });
            });
        h_flex()
            .w_full()
            .gap_4()
            .justify_between()
            .child(div().flex_1().min_w_0().truncate().child(name))
            .child(toggle)
            .into_any_element()
    }
}

impl Render for Accounts {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.asked_at.elapsed() > FRESH {
            self.load(cx);
        }
        let muted = cx.theme().muted_foreground;
        let providers = self.loaded.as_ref().map(|l| l.providers.clone());
        let mut rows = Vec::new();
        for provider in providers.unwrap_or_default() {
            rows.push(match provider.auth {
                AuthKind::ApiKey => self.key_row(&provider, window, cx),
                AuthKind::Siwc => self.account_row(&provider, cx),
            });
        }
        let models = self.loaded.as_ref().map(|l| l.models.clone());
        let models: Vec<AnyElement> = models
            .unwrap_or_default()
            .iter()
            .enumerate()
            .map(|(at, model)| self.model(at, model, cx))
            .collect();
        let error = self.error.clone().map(|error| {
            let line = div()
                .id("error")
                .role(Role::Alert)
                .aria_label(error.clone());
            line.text_color(cx.theme().danger).child(error)
        });
        let heading = |text: &'static str| {
            div()
                .pt_2()
                .font_weight(gpui::FontWeight::MEDIUM)
                .child(text)
        };
        let about = |text: &'static str| div().text_sm().text_color(muted).child(text);
        v_flex()
            .id("accounts")
            .role(Role::Group)
            .aria_label("Models and accounts")
            .w_full()
            .max_w(px(720.))
            .gap_3()
            .p_6()
            .child(div().text_xl().child("Models and accounts"))
            .children(error)
            .child(heading("Providers"))
            .child(about(
                "A key goes to the machine of the agent, into a file that only its user can \
                 read. The next request uses it.",
            ))
            .children(rows)
            .child(heading("Models in the menu"))
            .child(about(
                "A model that is switched off is not in the menu of the conversation.",
            ))
            .children(models)
    }
}
