use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use contract_auth::{AuthError, AuthKind, Credentials};
use contract_llm::{
    Block, Llm, LlmError, LlmErrorKind, LlmEvent, LlmProtocols, LlmRequest, LlmSink, Message,
    ModelId, ModelInfo, Origin, Protocol, ProtocolFn, ProtocolRequest, RegisterError, Reply,
    Secret,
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

pub struct Service {
    http: reqwest::Client,
    providers: Vec<(Provider, Catalog)>,
    default_model: Option<ModelId>,
    /// Only when a provider uses Sign in with ChatGPT.
    credentials: Option<Arc<dyn Credentials>>,
    protocols: Arc<Mutex<BTreeMap<Protocol, ProtocolFn>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Service {
    pub fn new(
        providers: Vec<Provider>,
        default_model: Option<ModelId>,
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
            providers: providers
                .into_iter()
                .map(|provider| (provider, Catalog::default()))
                .collect(),
            default_model,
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
    async fn attempt(&self, request: &LlmRequest, sink: &LlmSink) -> Result<Reply, LlmError> {
        let id = &request.model;
        let unavailable = |message| LlmError::new(LlmErrorKind::Unavailable, message);
        let provider = self.providers.iter().find(|(p, _)| p.id == id.provider);
        let (provider, catalog) = provider
            .ok_or_else(|| unavailable(format!("the provider `{}` is not enabled", id.provider)))?;
        let model = catalog.find(&self.http, provider, &id.model).await?;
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
        let secret = self.secret(provider).await?;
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
            tools: request.tools.clone(),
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
        Ok(Reply {
            origin,
            content: reply.content,
            stop: reply.stop,
            usage: reply.usage,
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
        let mut wait = FIRST_WAIT;
        for left in (0..=RETRIES).rev() {
            let error = match self.attempt(&request, &sink).await {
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
        for (provider, catalog) in &self.providers {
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
                });
            }
        }
        all
    }

    fn default_model(&self) -> Option<ModelId> {
        self.default_model.clone()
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
