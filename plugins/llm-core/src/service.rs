use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use contract_auth::{AuthError, AuthKind, Credentials, ProviderId};
use contract_llm::{
    Block, Effort, Llm, LlmError, LlmErrorKind, LlmEvent, LlmProtocols, LlmRequest, LlmSink,
    Message, ModelId, ModelInfo, Origin, Protocol, ProtocolFn, ProtocolRequest, ProviderInfo,
    RegisterError, Reply, Secret,
};
use mh_core::{Context, async_trait};

use crate::catalog::Catalog;
use crate::provider::Provider;

/// How often a call is tried again after a temporary failure.
const RETRIES: u32 = 3;
/// The wait before the first retry. It doubles each time.
const FIRST_WAIT: Duration = Duration::from_secs(1);
/// A provider that asks for a longer wait does not get another request.
const LONGEST_WAIT: Duration = Duration::from_secs(60);

pub struct Models {
    pub providers: Vec<(Provider, Catalog)>,
    default_model: Option<ModelId>,
}

impl Models {
    pub fn new(providers: Vec<Provider>, default_model: Option<ModelId>) -> Self {
        Self {
            providers: providers
                .into_iter()
                .map(|p| (p, Catalog::default()))
                .collect(),
            default_model,
        }
    }
}

pub struct Service {
    http: reqwest::Client,
    models: tokio::sync::watch::Receiver<Arc<Models>>,
    /// Only when a provider uses Sign in with ChatGPT.
    credentials: Option<Arc<dyn Credentials>>,
    protocols: Arc<Mutex<BTreeMap<Protocol, ProtocolFn>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Service {
    pub fn new(
        models: tokio::sync::watch::Receiver<Arc<Models>>,
        credentials: Option<Arc<dyn Credentials>>,
    ) -> reqwest::Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            // Our own headers would go to the other server too.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("mh/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self {
            http,
            models,
            credentials,
            protocols: Arc::default(),
        })
    }

    /// The key or the token for a request to this provider.
    async fn secret(&self, provider: &Provider) -> Result<Secret, LlmError> {
        match (provider.auth, &self.credentials) {
            (AuthKind::ApiKey, _) => provider.key(),
            (AuthKind::Siwc, Some(credentials)) => {
                let token = credentials.access_token(provider.id.clone()).await;
                token.map_err(no_token)
            }
            (AuthKind::Siwc, None) => unreachable!("the plugin requires `Credentials`"),
        }
    }

    /// One attempt.
    async fn attempt(
        &self,
        models: &Models,
        request: &LlmRequest,
        sink: &LlmSink,
    ) -> Result<Reply, LlmError> {
        let id = &request.model;
        let unavailable = |message| LlmError::new(LlmErrorKind::Unavailable, message);
        let provider = models.providers.iter().find(|(p, _)| p.id == id.provider);
        let (provider, catalog) = provider
            .ok_or_else(|| unavailable(format!("the provider `{}` is not enabled", id.provider)))?;
        let secret = self.secret(provider).await?;
        let plan_token =
            (provider.auth == AuthKind::Siwc && request.effort.is_some()).then_some(&secret);
        let model = catalog
            .find(&self.http, provider, &id.model, plan_token)
            .await?;
        let run = lock(&self.protocols).get(&model.protocol).cloned();
        let run = run.ok_or_else(|| {
            unavailable(format!(
                "`{id}` needs the protocol `{}`, and no plugin for it is enabled",
                model.protocol
            ))
        })?;

        let settings = &provider.settings;
        let mut headers: Vec<(String, String)> = settings
            .headers
            .iter()
            .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
            .collect();
        if let Some(name) = &settings.session_header {
            headers.push((name.to_ascii_lowercase(), request.session.0.clone()));
        }
        let origin = Origin {
            model: id.clone(),
            auth: provider.auth,
        };
        // Some providers refuse a level that the model does not have, and others do
        // something else with it without a word. So only a listed level is sent.
        let effort = request.effort.clone();
        let effort = effort.filter(|effort| model.efforts.contains(&effort.0));
        let native_web_search = settings.native_web_search
            && request.allow_web_search
            && matches!(
                model.protocol,
                Protocol::OpenaiResponses | Protocol::AnthropicMessages
            );
        let request = ProtocolRequest {
            session: request.session.clone(),
            base_url: model.base_url,
            auth: provider.auth,
            secret: secret.clone(),
            headers,
            model: model.name,
            max_output: model.max_output,
            system: request.system.clone(),
            messages: without_foreign_reasoning(&request.messages, &origin),
            native_web_search,
            tools: request
                .tools
                .iter()
                .filter(|tool| !native_web_search || tool.name != "web_search")
                .cloned()
                .collect(),
            reasoning: model.reasons,
            effort,
        };
        let reply = run.call((request, sink.clone())).await;
        let reply = reply.map_err(|_| {
            unavailable(format!(
                "the plugin for the protocol `{}` stopped during the call",
                model.protocol
            ))
        })?;
        let reply = match reply {
            Err(error) if error.kind == LlmErrorKind::Revoked => {
                if let (AuthKind::Siwc, Some(credentials)) = (provider.auth, &self.credentials) {
                    credentials.revoked(provider.id.clone(), &secret).await;
                    return Err(no_token(AuthError::SignInAgain(provider.id.clone())));
                }
                return Err(LlmError {
                    kind: LlmErrorKind::Auth,
                    ..error
                });
            }
            reply => reply?,
        };
        let mut usage = reply.usage;
        // The plan of ChatGPT has no price for a call.
        if provider.auth == AuthKind::ApiKey {
            let price = model.price.as_ref();
            usage.cost = price.and_then(|price| price.cost(&usage, SystemTime::now()));
        }
        Ok(Reply {
            origin,
            content: reply.content,
            stop: reply.stop,
            usage,
        })
    }
}

fn no_token(error: AuthError) -> LlmError {
    let kind = match error {
        AuthError::Temporary(_) => LlmErrorKind::Temporary,
        _ => LlmErrorKind::Auth,
    };
    LlmError::new(kind, error.to_string())
}

/// Whether a model can get the reasoning that another one made: only when the provider,
/// the model and the kind of account are the same. Others drop it without a word, or
/// refuse the whole request.
///
/// The Claude models of one provider are different. The API drops what a model cannot
/// read, and a gap in the middle would make the reasoning after it useless.
fn takes_reasoning(origin: &Origin, from: &Origin) -> bool {
    let is_claude = |id: &ModelId| {
        let name = id.model.rsplit('/').next().unwrap_or_default();
        name.starts_with("claude-")
    };
    let (to, by) = (&origin.model, &from.model);
    origin == from
        || (origin.auth == from.auth
            && to.provider == by.provider
            && is_claude(to)
            && is_claude(by))
}

fn without_foreign_reasoning(messages: &[Message], origin: &Origin) -> Vec<Message> {
    let clean = |message: &Message| match message {
        Message::Assistant {
            origin: from,
            content,
        } if !from
            .as_ref()
            .is_some_and(|from| takes_reasoning(origin, from)) =>
        {
            let is_kept = |block: &&Block| !matches!(block, Block::Reasoning { .. });
            Message::Assistant {
                origin: from.clone(),
                content: content.iter().filter(is_kept).cloned().collect(),
            }
        }
        other => other.clone(),
    };
    messages.iter().map(clean).collect()
}

#[async_trait]
impl Llm for Service {
    async fn call(&self, request: LlmRequest, sink: LlmSink) -> Result<Reply, LlmError> {
        let models = self.models.borrow().clone();
        let mut wait = FIRST_WAIT;
        for left in (0..=RETRIES).rev() {
            let error = match self.attempt(&models, &request, &sink).await {
                Err(error) if error.kind == LlmErrorKind::Temporary && left > 0 => error,
                result => return result,
            };
            let this_wait = error.retry_after.unwrap_or(wait);
            if this_wait > LONGEST_WAIT {
                return Err(error);
            }
            tracing::info!(model = %request.model, %error, ?this_wait, "a model call is tried again");
            sink.send(LlmEvent::Retry {
                error: error.message,
                wait: this_wait,
            });
            tokio::time::sleep(this_wait).await;
            wait *= 2;
        }
        unreachable!("the last attempt returns")
    }

    async fn models(&self) -> Vec<ModelInfo> {
        let mut all = Vec::new();
        let models = self.models.borrow().clone();
        for (provider, catalog) in &models.providers {
            let token = match provider.auth {
                AuthKind::ApiKey => None,
                AuthKind::Siwc => match self.secret(provider).await {
                    Ok(token) => Some(token),
                    Err(error) => {
                        tracing::warn!(provider = %provider.id, %error, "cannot list the models");
                        continue;
                    }
                },
            };
            let models = catalog.all(&self.http, provider, token.as_ref()).await;
            // `list` has logged the error.
            for model in models.unwrap_or_default() {
                all.push(ModelInfo {
                    id: ModelId {
                        provider: provider.id.clone(),
                        model: model.name,
                    },
                    context_window: model.context_window,
                    efforts: model.efforts.into_iter().map(Effort).collect(),
                    images: model.images,
                });
            }
        }
        all
    }

    fn default_model(&self) -> Option<ModelId> {
        self.models.borrow().default_model.clone()
    }

    fn providers(&self) -> Vec<ProviderInfo> {
        let info = |(provider, _): &(Provider, Catalog)| ProviderInfo {
            id: provider.id.clone(),
            auth: provider.auth,
            key: provider.key_source(),
        };
        self.models.borrow().providers.iter().map(info).collect()
    }

    async fn set_api_key(&self, id: ProviderId, key: Option<Secret>) -> Result<(), LlmError> {
        let refused = |message: String| LlmError::new(LlmErrorKind::Refused, message);
        let models = self.models.borrow().clone();
        let provider = models.providers.iter().find(|(p, _)| p.id == id);
        let (provider, _) =
            provider.ok_or_else(|| refused(format!("the provider `{id}` is not enabled")))?;
        if provider.auth != AuthKind::ApiKey {
            let message = format!("the provider `{id}` uses a sign-in, not a key");
            return Err(refused(message));
        }
        if key
            .as_ref()
            .is_some_and(|key| key.expose().trim().is_empty())
        {
            return Err(refused("the key is empty".to_string()));
        }
        let provider = provider.clone();
        let write = move || provider.set_key(key.as_ref());
        let written = tokio::task::spawn_blocking(write).await;
        let failed = |error: &dyn std::fmt::Display| {
            let message = format!("cannot write the key of the provider `{id}`: {error}");
            LlmError::new(LlmErrorKind::Unavailable, message)
        };
        written.map_err(|e| failed(&e))?.map_err(|e| failed(&e))
    }
}

impl LlmProtocols for Service {
    fn register(
        &self,
        ctx: &Context,
        protocol: Protocol,
        run: ProtocolFn,
    ) -> Result<(), RegisterError> {
        {
            let mut protocols = lock(&self.protocols);
            if protocols.contains_key(&protocol) {
                return Err(RegisterError::Duplicate(protocol));
            }
            protocols.insert(protocol, run);
        }
        let protocols = self.protocols.clone();
        let undo = async move { drop(lock(&protocols).remove(&protocol)) };
        ctx.effect(undo).map_err(|error| {
            lock(&self.protocols).remove(&protocol);
            error.into()
        })
    }
}
