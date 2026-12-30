use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use contract_llm::{
    Block, Llm, LlmError, LlmErrorKind, LlmEvent, LlmProtocols, LlmRequest, LlmSink, Message,
    ModelId, ModelInfo, Origin, Protocol, ProtocolFn, ProtocolRequest, RegisterError, Reply,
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
    protocols: Arc<Mutex<BTreeMap<Protocol, ProtocolFn>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Service {
    pub fn new(providers: Vec<Provider>, default_model: Option<ModelId>) -> reqwest::Result<Self> {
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
            protocols: Arc::default(),
        })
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
        let request = ProtocolRequest {
            base_url: model.base_url,
            auth: provider.auth,
            secret: provider.key()?,
            headers,
            model: model.name,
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
        })??;
        Ok(Reply {
            origin,
            content: reply.content,
            stop: reply.stop,
            usage: reply.usage,
        })
    }
}

/// Reasoning goes back only to the provider, model and account type that made it.
/// Others drop it without a word, or refuse the whole request.
fn without_foreign_reasoning(messages: &[Message], origin: &Origin) -> Vec<Message> {
    let clean = |message: &Message| match message {
        Message::Assistant {
            origin: from,
            content,
        } if from.as_ref() != Some(origin) => {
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
            // `list` has logged the error.
            for model in catalog.all(&self.http, provider).await.unwrap_or_default() {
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
