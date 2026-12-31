//! The provider table: built-in values with the settings of the user on top.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use contract_auth::{AuthKind, ProviderId};
use contract_llm::{KeySource, LlmError, LlmErrorKind, ModelId, Protocol, Secret};
use serde::Deserialize;

use crate::price::Rates;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    /// The providers that can be used.
    pub providers: Vec<String>,
    /// For sessions and agents that do not name a model.
    pub default_model: Option<ModelId>,
    /// How to authenticate at a provider. The default is `api-key`.
    pub auth: BTreeMap<String, AuthKind>,
    /// Changes of a built-in provider, or a provider that is not built in.
    pub provider: BTreeMap<String, ProviderSettings>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ProviderSettings {
    /// Opt in to hosted search for Responses and Messages.
    pub native_web_search: bool,
    pub base_url: BTreeMap<Protocol, String>,
    /// The environment variable with the key.
    pub api_key_env: Option<String>,
    pub headers: BTreeMap<String, String>,
    /// Models that are not in the list of the provider, or that need other values.
    pub models: BTreeMap<String, ModelSettings>,
    /// The protocol of models that neither `models` nor the list of the provider has.
    pub protocol: Option<Protocol>,
    /// The URL of a model list in the format of the OpenCode gateways.
    pub model_list: Option<String>,
    /// The name of a header that carries the id of the session.
    pub session_header: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSettings {
    pub protocol: Protocol,
    pub context_window: Option<u64>,
    /// The most tokens that the model can write.
    pub max_output: Option<u64>,
    /// The reasoning efforts that the model takes. Without them it has no such setting.
    #[serde(default)]
    pub efforts: Vec<String>,
    /// The media types of the pictures that the model takes, like `image/png`. Without
    /// them it gets none.
    #[serde(default)]
    pub images: Vec<String>,
    /// In US dollars for a million tokens. Without it the cost of a call is not known.
    pub price: Option<Rates>,
}

#[derive(Clone, Debug)]
pub struct Provider {
    pub id: ProviderId,
    pub auth: AuthKind,
    pub settings: ProviderSettings,
    /// The protocols whose base URL the user set. A model list cannot change these.
    pub pinned: Vec<Protocol>,
    config_dir: PathBuf,
}

const BUILT_IN: [&str; 4] = ["openai", "anthropic", "opencode-zen", "opencode-go"];

fn built_in(name: &str) -> Option<ProviderSettings> {
    let openai = |base: &str| {
        let both = [Protocol::OpenaiChat, Protocol::OpenaiResponses];
        both.map(|protocol| (protocol, format!("{base}/openai/v1")))
    };
    let gateway = |base: &str, list: &str| {
        let mut base_url = BTreeMap::from(openai(base));
        base_url.insert(Protocol::AnthropicMessages, format!("{base}/anthropic/v1"));
        ProviderSettings {
            base_url,
            api_key_env: Some("OPENCODE_API_KEY".into()),
            model_list: Some(list.into()),
            session_header: Some("x-opencode-session".into()),
            ..ProviderSettings::default()
        }
    };
    let direct = |protocols: &[Protocol], base: &str, key: &str| ProviderSettings {
        base_url: protocols.iter().map(|p| (*p, base.to_string())).collect(),
        api_key_env: Some(key.into()),
        protocol: protocols.first().copied(),
        ..ProviderSettings::default()
    };
    Some(match name {
        "openai" => direct(
            &[Protocol::OpenaiResponses, Protocol::OpenaiChat],
            "https://api.openai.com/v1",
            "OPENAI_API_KEY",
        ),
        "anthropic" => direct(
            &[Protocol::AnthropicMessages],
            "https://api.anthropic.com/v1",
            "ANTHROPIC_API_KEY",
        ),
        "opencode-zen" => gateway(
            "https://opencode.ai/inference",
            "https://opencode.ai/zen/v1/models",
        ),
        "opencode-go" => gateway(
            "https://opencode.ai/inference/go",
            "https://opencode.ai/inference/go/v1/models",
        ),
        _ => return None,
    })
}

/// The table for these settings, or what is wrong with them.
pub fn providers(settings: &Settings, config_dir: &Path) -> Result<Vec<Provider>, String> {
    let enabled = |name: &str| settings.providers.iter().any(|p| p == name);
    for name in settings.auth.keys().chain(settings.provider.keys()) {
        if !enabled(name) {
            return Err(format!("the provider `{name}` is not in `providers`"));
        }
    }
    if let Some(model) = &settings.default_model
        && !enabled(model.provider.as_str())
    {
        return Err(format!(
            "`default_model` is `{model}`, but its provider is not in `providers`"
        ));
    }

    let mut out: Vec<Provider> = Vec::new();
    for name in &settings.providers {
        if name.is_empty() || name.contains('/') || name.starts_with('.') {
            return Err(format!("`{name}` is not a valid name for a provider"));
        }
        if out.iter().any(|p| p.id.as_str() == name) {
            return Err(format!("the provider `{name}` is listed twice"));
        }
        let user = settings.provider.get(name);
        let settings_of = match (built_in(name), user) {
            (Some(base), Some(user)) => user.clone().over(base),
            (Some(base), None) => base,
            (None, Some(user)) => user.clone(),
            (None, None) => {
                return Err(format!(
                    "the provider `{name}` is not built in, so it needs a table \
                     `provider.{name}`. Built in are {}",
                    BUILT_IN.join(", ")
                ));
            }
        };
        for (model, of_model) in &settings_of.models {
            if !settings_of.base_url.contains_key(&of_model.protocol) {
                return Err(format!(
                    "the model `{name}/{model}` uses the protocol `{0}`, but the provider has \
                     no `base_url` for `{0}`",
                    of_model.protocol
                ));
            }
        }
        let auth = settings.auth.get(name).copied();
        let auth = auth.unwrap_or(AuthKind::ApiKey);
        if auth == AuthKind::Siwc {
            if name != "openai" {
                return Err(format!(
                    "the provider `{name}` has no Sign in with ChatGPT, only `openai` does"
                ));
            }
            let mut models = settings_of.models.iter();
            if let Some((model, _)) = models.find(|(_, m)| m.protocol != Protocol::OpenaiResponses)
            {
                return Err(format!(
                    "the model `{name}/{model}` must use the protocol `openai-responses`: \
                     Sign in with ChatGPT works with no other"
                ));
            }
        }
        out.push(Provider {
            id: ProviderId::new(name),
            auth,
            settings: settings_of,
            pinned: user.map_or_else(Vec::new, |u| u.base_url.keys().copied().collect()),
            config_dir: config_dir.to_owned(),
        });
    }
    Ok(out)
}

impl ProviderSettings {
    /// The values of `self`, and those of `base` where `self` has none.
    fn over(self, mut base: Self) -> Self {
        for url in self.base_url {
            base.base_url.insert(url.0, url.1);
        }
        base.headers.extend(self.headers);
        base.models.extend(self.models);
        Self {
            native_web_search: self.native_web_search,
            base_url: base.base_url,
            api_key_env: self.api_key_env.or(base.api_key_env),
            headers: base.headers,
            models: base.models,
            protocol: self.protocol.or(base.protocol),
            model_list: self.model_list.or(base.model_list),
            session_header: self.session_header.or(base.session_header),
        }
    }
}

impl Provider {
    /// Both the process environment and .env take precedence over keys/<provider>.
    fn key_in_env(&self) -> Option<String> {
        let variable = self.settings.api_key_env.as_deref()?;
        mh_profile::env_key(&self.config_dir, variable)
    }

    fn key_file(&self) -> PathBuf {
        self.config_dir.join("keys").join(self.id.as_str())
    }

    fn key_in_file(&self) -> Option<String> {
        let key = std::fs::read_to_string(self.key_file()).ok()?;
        let key = key.trim().to_string();
        (!key.is_empty()).then_some(key)
    }

    /// Where the key of the next call comes from.
    pub fn key_source(&self) -> KeySource {
        if self.auth != AuthKind::ApiKey {
            KeySource::None
        } else if self.key_in_env().is_some() {
            KeySource::Env
        } else if self.key_in_file().is_some() {
            KeySource::File
        } else {
            KeySource::None
        }
    }

    /// Writes the key file, or removes it with `None`. Only the user can read it.
    pub fn set_key(&self, key: Option<&Secret>) -> std::io::Result<()> {
        use std::io::Write as _;
        use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};

        let key_file = self.key_file();
        let Some(key) = key else {
            return match std::fs::remove_file(&key_file) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            };
        };
        let dir = key_file.parent().unwrap_or(Path::new("."));
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700).create(dir)?;
        // A reader sees the old key or the new one, never a half.
        // No provider has a name that begins with a dot.
        let name = key_file.file_name().unwrap_or_default().to_string_lossy();
        let new = key_file.with_file_name(format!(".{name}.new"));
        let _ = std::fs::remove_file(&new);
        let mut options = std::fs::OpenOptions::new();
        let mut file = options
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&new)?;
        let written = file
            .write_all(key.expose().trim().as_bytes())
            .and_then(|()| file.sync_all())
            .and_then(|()| std::fs::rename(&new, &key_file));
        if written.is_err() {
            let _ = std::fs::remove_file(&new);
        }
        written
    }

    /// The key of the API. Reads it each time, so a new one works without a restart.
    pub fn key(&self) -> Result<Secret, LlmError> {
        let variable = self.settings.api_key_env.as_deref();
        let key = self.key_in_env().or_else(|| self.key_in_file());
        key.map(Secret::new).ok_or_else(|| {
            let or_variable = match variable {
                Some(name) => format!(
                    "set {name} in the environment or {}, or ",
                    self.config_dir.join(".env").display()
                ),
                None => String::new(),
            };
            let message = format!(
                "there is no key for the provider `{}`: {or_variable}put it in the file {}",
                self.id,
                self.key_file().display()
            );
            LlmError::new(LlmErrorKind::Auth, message)
        })
    }
}

#[cfg(test)]
mod tests {
    use mh_profile::PluginConfig;

    use super::*;

    const EXAMPLE: &str = r#"
providers = ["openai", "local"]
default_model = "local/some/model"

[auth]
openai = "api-key"

[provider.local]
base_url = { openai-responses = "http://127.0.0.1:1/v1", openai-chat = "http://127.0.0.1:1/v1" }
api_key_env = "LOCAL_KEY"
headers = { x-a = "b" }
protocol = "openai-responses"
model_list = "http://127.0.0.1:1/models"
session_header = "x-session"

[provider.local.models.m]
protocol = "openai-chat"
context_window = 1000
max_output = 100
"#;

    fn table(text: &str) -> Result<Vec<Provider>, String> {
        let settings = toml_settings(text);
        providers(&settings, Path::new("/config"))
    }

    fn toml_settings(text: &str) -> Settings {
        let dir = tempfile::tempdir().unwrap();
        let block = text.replace("\n[", "\n[plugin.llm-core.");
        let whole = format!("[profile]\nplugins = [\"llm-core\"]\n[plugin.llm-core]\n{block}");
        std::fs::write(dir.path().join("p.toml"), whole).unwrap();
        let profiles = mh_profile::Profiles {
            builtin: &[],
            dir: dir.path().to_path_buf(),
        };
        let profile = profiles.read("p").unwrap();
        let plugins = profile.plugins(&["llm-core"]).unwrap();
        plugins[0].config.parse().unwrap()
    }

    #[test]
    fn unknown_settings_are_refused() {
        PluginConfig::assert_no_unknown_fields::<Settings>(EXAMPLE);
    }

    #[test]
    fn the_settings_lie_on_top_of_the_built_in_values() {
        let table = table(
            "providers = [\"opencode-go\", \"openai\"]\n\
             [provider.opencode-go]\n\
             base_url = { openai-chat = \"http://here\" }\n\
             headers = { user-agent = \"x\" }\n",
        )
        .unwrap();
        let go = &table[0].settings;
        assert_eq!(go.base_url[&Protocol::OpenaiChat], "http://here");
        assert_eq!(
            go.base_url[&Protocol::OpenaiResponses],
            "https://opencode.ai/inference/go/openai/v1"
        );
        assert_eq!(go.session_header.as_deref(), Some("x-opencode-session"));
        assert_eq!(table[1].settings.protocol, Some(Protocol::OpenaiResponses));
    }

    #[test]
    fn mistakes_are_named() {
        for (text, expected) in [
            ("providers = [\"nope\"]", "`nope` is not built in"),
            ("providers = [\"openai\", \"openai\"]", "listed twice"),
            ("providers = [\"../x\"]", "not a valid name"),
            ("default_model = \"openai/x\"", "is not in `providers`"),
            ("[auth]\nopenai = \"siwc\"", "is not in `providers`"),
            (
                "providers = [\"openai\"]\n[provider.openai.models]\n\
                 m = { protocol = \"anthropic-messages\" }",
                "has no `base_url` for `anthropic-messages`",
            ),
            (
                "providers = [\"anthropic\"]\n[auth]\nanthropic = \"siwc\"",
                "only `openai` does",
            ),
            (
                "providers = [\"openai\"]\n[auth]\nopenai = \"siwc\"\n[provider.openai.models]\n\
                 m = { protocol = \"openai-chat\" }",
                "works with no other",
            ),
        ] {
            let text = if text.starts_with('[') {
                format!("\n{text}")
            } else {
                text.to_string()
            };
            let error = table(&text).unwrap_err();
            assert!(error.contains(expected), "{text}: {error}");
        }
    }

    #[test]
    fn dotenv_takes_precedence_over_the_key_file_and_is_reread() {
        let dir = tempfile::tempdir().unwrap();
        let settings = toml_settings(
            "providers = [\"openai\"]\n[provider.openai]\napi_key_env = \"MH_TEST_DOTENV_KEY\"",
        );
        let provider = providers(&settings, dir.path()).unwrap().remove(0);
        provider.set_key(Some(&Secret::new("fallback"))).unwrap();
        let file = dir.path().join(".env");
        std::fs::write(&file, "export MH_TEST_DOTENV_KEY='a#b=c' # comment\n").unwrap();
        assert_eq!(provider.key_source(), KeySource::Env);
        assert_eq!(provider.key().unwrap().expose(), "a#b=c");
        std::fs::write(file, "MH_TEST_DOTENV_KEY=\n").unwrap();
        assert_eq!(provider.key_source(), KeySource::File);
        assert_eq!(provider.key().unwrap().expose(), "fallback");
    }

    #[test]
    fn a_key_can_be_in_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings {
            providers: vec!["p".into()],
            provider: BTreeMap::from([("p".into(), ProviderSettings::default())]),
            ..Settings::default()
        };
        let provider = providers(&settings, dir.path()).unwrap().remove(0);
        let error = provider.key().unwrap_err();
        assert_eq!(error.kind, LlmErrorKind::Auth);
        std::fs::create_dir(dir.path().join("keys")).unwrap();
        std::fs::write(dir.path().join("keys/p"), "abc\n").unwrap();
        let key = provider.key().unwrap();
        assert_eq!(key.expose(), "abc");
        assert_eq!(format!("{key:?}"), "Secret");
    }
}
