//! Which protocol, base URL and context window a model has.

use std::sync::Arc;
use std::time::Duration;

use contract_auth::AuthKind;
use contract_llm::{LlmError, LlmErrorKind, Protocol, Secret};
use serde_json::Value;
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::price::Price;
use crate::provider::Provider;

/// How long a model list is used before it is read again.
const MAX_AGE: Duration = Duration::from_secs(3600);
const LIST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub name: String,
    pub protocol: Protocol,
    pub base_url: String,
    pub context_window: Option<u64>,
    pub max_output: Option<u64>,
    /// The reasoning efforts that the model takes. Empty when it has no such setting,
    /// or when nothing says which ones it has.
    pub efforts: Vec<String>,
    /// None when the provider did not describe input modalities.
    pub images: Option<Vec<String>>,
    /// Something says that the model reasons. Only then a request asks for the
    /// readable form of the reasoning: a model that does not reason can refuse that.
    pub reasons: bool,
    /// `None` when nothing says what a call costs.
    pub price: Option<Price>,
}

/// The model list of one provider. Reads it when somebody needs it.
#[derive(Default)]
pub struct Catalog {
    list: Mutex<Option<(Instant, Arc<Vec<Model>>)>>,
}

fn unavailable(message: String) -> LlmError {
    LlmError::new(LlmErrorKind::Unavailable, message)
}

impl Catalog {
    pub async fn find(
        &self,
        http: &reqwest::Client,
        provider: &Provider,
        name: &str,
        plan_token: Option<&Secret>,
    ) -> Result<Model, LlmError> {
        if let Some(model) = named(provider).find(|model| model.name == name) {
            return Ok(model);
        }
        // A plan call needs the list only to validate a requested effort.
        if (provider.auth == AuthKind::ApiKey || plan_token.is_some())
            && let Some(model) = self
                .list(http, provider, plan_token)
                .await?
                .iter()
                .find(|model| model.name == name)
        {
            return Ok(model.clone());
        }
        let settings = &provider.settings;
        let protocol = match provider.auth {
            AuthKind::ApiKey => settings.protocol,
            AuthKind::Siwc => Some(Protocol::OpenaiResponses),
        };
        let other = protocol.and_then(|protocol| {
            Some(Model {
                name: name.to_string(),
                protocol,
                base_url: base_url(provider, protocol)?,
                context_window: None,
                max_output: None,
                efforts: Vec::new(),
                images: None,
                reasons: false,
                price: None,
            })
        });
        other.ok_or_else(|| {
            unavailable(format!(
                "the provider `{}` has no model `{name}`",
                provider.id
            ))
        })
    }

    /// `token` is the access token of a provider with Sign in with ChatGPT.
    pub async fn all(
        &self,
        http: &reqwest::Client,
        provider: &Provider,
        token: Option<&Secret>,
    ) -> Result<Vec<Model>, LlmError> {
        let mut all: Vec<Model> = named(provider).collect();
        for model in self.list(http, provider, token).await?.iter() {
            if !all.iter().any(|other| other.name == model.name) {
                all.push(model.clone());
            }
        }
        Ok(all)
    }

    async fn list(
        &self,
        http: &reqwest::Client,
        provider: &Provider,
        token: Option<&Secret>,
    ) -> Result<Arc<Vec<Model>>, LlmError> {
        let url = match token {
            Some(_) => {
                base_url(provider, Protocol::OpenaiResponses).map(|base| format!("{base}/models"))
            }
            None => provider.settings.model_list.clone(),
        };
        let Some(url) = &url else {
            return Ok(Arc::default());
        };
        // Held during the request, so that two callers do not both ask.
        let mut cached = self.list.lock().await;
        if let Some((at, list)) = &*cached
            && at.elapsed() < MAX_AGE
        {
            return Ok(list.clone());
        }
        let read = async {
            let mut request = http.get(url).timeout(LIST_TIMEOUT);
            for (name, value) in list_headers(provider, url) {
                request = request.header(name, value);
            }
            if let Some(token) = token {
                request = request.bearer_auth(token.expose());
            }
            let response = request.send().await.map_err(|e| e.without_url())?;
            // Not `error_for_status`: it accepts a redirect.
            anyhow::ensure!(response.status().is_success(), "{}", response.status());
            anyhow::Ok(
                response
                    .json::<Value>()
                    .await
                    .map_err(|e| e.without_url())?,
            )
        };
        let list = match read.await {
            Ok(body) if token.is_some() => Arc::new(parse_plan(provider, &body)),
            Ok(body) => Arc::new(parse(provider, &body)),
            Err(error) => {
                tracing::warn!(provider = %provider.id, %error, "cannot read the model list");
                let Some((_, old)) = &*cached else {
                    let message = format!(
                        "cannot read the model list of the provider `{}`: {error}",
                        provider.id
                    );
                    return Err(LlmError::new(LlmErrorKind::Temporary, message));
                };
                old.clone()
            }
        };
        *cached = Some((Instant::now(), list.clone()));
        Ok(list)
    }
}

fn base_url(provider: &Provider, protocol: Protocol) -> Option<String> {
    let url = provider.settings.base_url.get(&protocol)?;
    Some(url.trim_end_matches('/').to_string())
}

/// The headers are for the servers that get the model calls. They can hold a key, so the
/// list gets them only when it comes from one of those.
fn list_headers<'a>(
    provider: &'a Provider,
    url: &str,
) -> impl Iterator<Item = (&'a String, &'a String)> {
    let settings = &provider.settings;
    let is_same = settings
        .base_url
        .values()
        .any(|base| same_origin(base, url));
    settings.headers.iter().filter(move |_| is_same)
}

/// The key goes to the base URL, so a list must not name another server.
fn same_origin(a: &str, b: &str) -> bool {
    match (reqwest::Url::parse(a), reqwest::Url::parse(b)) {
        (Ok(a), Ok(b)) => a.origin() == b.origin(),
        _ => false,
    }
}

/// The models from the settings.
fn named(provider: &Provider) -> impl Iterator<Item = Model> + '_ {
    provider.settings.models.iter().filter_map(|(name, model)| {
        Some(Model {
            name: name.clone(),
            protocol: model.protocol,
            base_url: base_url(provider, model.protocol)?,
            context_window: model.context_window,
            max_output: model.max_output,
            efforts: model.efforts.clone(),
            images: Some(model.images.clone()),
            reasons: !model.efforts.is_empty(),
            price: model.price.map(Price::from),
        })
    })
}

const API_NAMES: [(&str, Protocol); 3] = [
    ("responses", Protocol::OpenaiResponses),
    ("messages", Protocol::AnthropicMessages),
    ("chat-completions", Protocol::OpenaiChat),
];

/// Gateways may list exact media types. Codex uses `image` for the whole category.
fn picture_types(inputs: &Value) -> Option<Vec<String>> {
    let inputs = inputs.as_array()?;
    let mut types = Vec::new();
    for input in inputs {
        let kind = input.as_str()?;
        if kind == "image" {
            return Some(
                ["image/png", "image/jpeg", "image/gif", "image/webp"]
                    .map(String::from)
                    .into(),
            );
        }
        if kind.starts_with("image/") {
            types.push(kind.to_owned());
        }
    }
    Some(types)
}

/// Reads the list format of the OpenCode gateways. Entries that make no sense are left
/// out.
fn parse(provider: &Provider, body: &Value) -> Vec<Model> {
    let entries = body["data"].as_array().into_iter().flatten();
    let chat = entries.filter(|entry| entry["type"].as_str().is_none_or(|t| t == "chat"));
    chat.filter_map(|entry| {
        let recommended = entry["recommended_api"].as_str();
        let api = |name: &str| entry["api"][name].as_object();
        let known = API_NAMES.iter().filter(|(name, _)| api(name).is_some());
        let best = known.max_by_key(|(name, _)| recommended == Some(name));
        // A model that lists none of our protocols, like Gemini, still takes Chat
        // Completions, which the gateway translates.
        let (api_name, protocol) = best.unwrap_or(&API_NAMES[2]);
        let listed = api(api_name).and_then(|api| api.get("base_url")?.as_str());
        let reasoning = &entry["capabilities"]["reasoning"];
        let efforts = reasoning["effort"].as_array().into_iter().flatten();
        let efforts = efforts.filter_map(Value::as_str).map(str::to_string);
        let efforts: Vec<String> = efforts.collect();
        Some(Model {
            name: entry["id"].as_str()?.to_string(),
            protocol: *protocol,
            base_url: {
                let own = base_url(provider, *protocol)?;
                let is_allowed =
                    |url: &&str| !provider.pinned.contains(protocol) && same_origin(url, &own);
                match listed.filter(is_allowed) {
                    Some(url) => url.trim_end_matches('/').to_string(),
                    None => own,
                }
            },
            context_window: entry["limit"]["context"].as_u64(),
            max_output: entry["limit"]["output"].as_u64(),
            reasons: reasoning["supported"] == true || !efforts.is_empty(),
            efforts,
            images: picture_types(&entry["modalities"]["input"]),
            price: Price::parse(&entry["cost"]),
        })
    })
    .collect()
}

/// Reads the models that a ChatGPT account can use.
fn parse_plan(provider: &Provider, body: &Value) -> Vec<Model> {
    let entries = body["models"].as_array().into_iter().flatten();
    let listed = entries.filter(|entry| entry["visibility"] == "list");
    let model = |entry: &Value| {
        let mut efforts = Vec::new();
        for level in entry["supported_reasoning_levels"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let Some(effort) = level["effort"].as_str().or_else(|| level.as_str()) else {
                continue;
            };
            if !effort.trim().is_empty() && !efforts.iter().any(|e| e == effort) {
                efforts.push(effort.to_string());
            }
        }
        Some(Model {
            name: entry["slug"].as_str()?.to_string(),
            protocol: Protocol::OpenaiResponses,
            base_url: base_url(provider, Protocol::OpenaiResponses)?,
            context_window: entry["context_window"].as_u64(),
            max_output: None,
            reasons: !efforts.is_empty(),
            efforts,
            images: picture_types(&entry["input_modalities"]),
            price: None,
        })
    };
    listed.filter_map(model).collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use serde_json::json;

    use super::*;
    use crate::price::Rates;
    use crate::provider::{ProviderSettings, Settings, providers};

    #[test]
    fn the_list_of_a_gateway_is_understood() {
        let mut settings = Settings {
            providers: vec!["opencode-go".into()],
            ..Settings::default()
        };
        let provider = &providers(&settings, Path::new("/")).unwrap()[0];
        let body = json!({"data": [
            {"id": "a", "type": "chat", "limit": {"context": 10, "output": 3}, "recommended_api": "responses",
             "modalities": {"input": ["text", "image/png", "image/jpeg", "video/mp4", "application/pdf"]},
             "capabilities": {"reasoning": {"supported": true, "effort": ["low", "max"]}},
             "cost": {"text": {"input": {"price": 2.0}, "output": {"price": 4.0}}},
             "api": {"responses": {"base_url": "https://opencode.ai/new/v1/"}}},
            {"id": "b", "type": "chat", "recommended_api": "chat-completions",
             "api": {"chat-completions": {"base_url": "https://elsewhere/v1"}, "messages": {"base_url": "https://m"}}},
            {"id": "gemini", "type": "chat", "recommended_api": "interactions",
             "api": {"interactions": {"base_url": "https://g"}}},
            {"id": "voice", "type": "speech", "api": {}},
            {"type": "chat"},
        ]});
        let list = parse(provider, &body);
        let model = |name: &str, protocol, base_url: &str, context_window| Model {
            name: name.into(),
            protocol,
            base_url: base_url.into(),
            context_window,
            max_output: context_window.map(|_| 3),
            reasons: context_window.is_some(),
            efforts: match context_window {
                Some(_) => vec!["low".to_string(), "max".to_string()],
                None => Vec::new(),
            },
            // Only the pictures of what the model takes in.
            images: context_window.map(|_| vec!["image/png".to_string(), "image/jpeg".to_string()]),
            price: context_window.map(|_| {
                Price::from(Rates {
                    input: 2.0,
                    output: 4.0,
                    ..Rates::default()
                })
            }),
        };
        let go = "https://opencode.ai/inference/go/openai/v1";
        assert_eq!(
            list,
            [
                model(
                    "a",
                    Protocol::OpenaiResponses,
                    "https://opencode.ai/new/v1",
                    Some(10)
                ),
                // The key does not go to another server.
                model("b", Protocol::OpenaiChat, go, None),
                model("gemini", Protocol::OpenaiChat, go, None),
            ]
        );

        // A base URL from the user wins, also on the same server.
        let own = "https://opencode.ai/own".to_string();
        let user = ProviderSettings {
            base_url: [(Protocol::OpenaiResponses, own.clone())].into(),
            ..ProviderSettings::default()
        };
        settings.provider.insert("opencode-go".into(), user);
        let provider = &providers(&settings, Path::new("/")).unwrap()[0];
        assert_eq!(parse(provider, &body)[0].base_url, own);

        let headers = BTreeMap::from([("x-key".to_string(), "secret".to_string())]);
        let mut provider = provider.clone();
        provider.settings.headers = headers;
        let list = "https://opencode.ai/models";
        assert_eq!(list_headers(&provider, list).count(), 1);
        for base in provider.settings.base_url.values_mut() {
            *base = "https://proxy.example/v1".to_string();
        }
        assert_eq!(list_headers(&provider, list).count(), 0);
    }
}
