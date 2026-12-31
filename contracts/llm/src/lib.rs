//! One model call, and the registry of the API protocols.

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
pub use contract_auth::Secret;
use contract_auth::{AuthKind, ProviderId};
use contract_session::{SessionId, ToolCallId};
use mh_core::{Callback, Context};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

/// The names of the Services in the config, in JS and in RPC.
pub const LLM: &str = "llm.service";
pub const LLM_PROTOCOLS: &str = "llm.protocols";

/// `provider/model`. The part of the model can contain `/`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModelId {
    pub provider: ProviderId,
    pub model: String,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is not a model id: it must be `provider/model`")]
pub struct InvalidModelId(String);

impl FromStr for ModelId {
    type Err = InvalidModelId;

    fn from_str(text: &str) -> Result<Self, InvalidModelId> {
        match text.split_once('/') {
            Some((provider, model)) if !provider.is_empty() && !model.is_empty() => Ok(Self {
                provider: ProviderId::new(provider),
                model: model.to_string(),
            }),
            _ => Err(InvalidModelId(text.to_string())),
        }
    }
}

impl fmt::Display for ModelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.provider, self.model)
    }
}

impl Serialize for ModelId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ModelId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: ModelId,
    pub context_window: Option<u64>,
    /// The reasoning efforts that the model can use. Empty when it has no such setting.
    #[serde(default)]
    pub efforts: Vec<Effort>,
    /// Accepted picture media types. None means unknown; an empty list means no pictures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<Vec<String>>,
}

impl ModelInfo {
    /// The effort to preselect in a picker: the user's level if supported, then
    /// `medium`, then the first level advertised by the model.
    pub fn preferred_effort(&self, wanted: Option<&Effort>) -> Option<&Effort> {
        wanted
            .and_then(|wanted| self.efforts.iter().find(|effort| *effort == wanted))
            .or_else(|| self.efforts.iter().find(|effort| effort.0 == "medium"))
            .or_else(|| self.efforts.first())
    }
}

/// A picture for the model.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Image {
    /// `image/png`, `image/jpeg`, `image/gif` or `image/webp`.
    pub media_type: String,
    /// The bytes of the file, as base64.
    pub data: String,
}

impl Image {
    /// The media type that the first bytes show. The name of a file can say something
    /// else, and some providers refuse a picture whose type is not the one of its
    /// bytes. `None` when it is none of the four kinds.
    pub fn kind(&self) -> Option<&'static str> {
        let data = self.data.as_str();
        let is_webp = data.starts_with("UklGR") && data.get(12..16) == Some("RUJQ");
        match data {
            _ if data.starts_with("iVBORw0KGgo") => Some("image/png"),
            _ if data.starts_with("/9j/") => Some("image/jpeg"),
            _ if data.starts_with("R0lGODdh") || data.starts_with("R0lGODlh") => Some("image/gif"),
            _ if is_webp => Some("image/webp"),
            _ => None,
        }
    }
}

/// Without the bytes: they can be megabytes, and a log has no use for them.
impl fmt::Debug for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let size = self.data.len();
        write!(f, "Image({}, {size} bytes of base64)", self.media_type)
    }
}

/// How much a model reasons, for example `low`, `high` or `max`. Each model has its own
/// levels, and [`ModelInfo::efforts`] lists them.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Effort(pub String);

impl fmt::Display for Effort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A provider of the table, and where its key comes from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderInfo {
    pub id: ProviderId,
    pub auth: AuthKind,
    /// [`KeySource::None`] for a provider with Sign in with ChatGPT.
    pub key: KeySource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeySource {
    /// The process environment or the config directory's .env supplies the key.
    Env,
    /// The file `keys/<provider>` in the config directory.
    File,
    None,
}

/// Tokens of one or more model calls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    /// All input, with the part that came from a cache.
    pub input: u64,
    pub output: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub cache_write: u64,
    /// `None` when the price is not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<Cost>,
}

impl Usage {
    /// Adds a call. The cost of the sum is known only if both costs are.
    pub fn plus(self, other: Self) -> Self {
        Self {
            input: self.input + other.input,
            output: self.output + other.output,
            cache_read: self.cache_read + other.cache_read,
            cache_write: self.cache_write + other.cache_write,
            cost: self
                .cost
                .zip(other.cost)
                .map(|(a, b)| Cost { usd: a.usd + b.usd }),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cost {
    pub usd: f64,
}

/// Who made a reply. Reasoning goes back only to the same origin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    pub model: ModelId,
    pub auth: AuthKind,
}

/// One entry of the history that a model gets.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum Message {
    User {
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<Image>,
    },
    Assistant {
        /// `None` for a message that no model made.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<Origin>,
        content: Vec<Block>,
    },
    ToolResult {
        call: ToolCallId,
        content: String,
        #[serde(default)]
        is_error: bool,
    },
}

impl Message {
    /// What a user says, without a picture.
    pub fn user(text: impl Into<String>) -> Self {
        Self::User {
            text: text.into(),
            images: Vec::new(),
        }
    }
}

/// One part of a reply. The order of the parts is part of the reply.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Block {
    Text {
        text: String,
        /// OpenAI: `commentary` or `final_answer`. It has to be sent back.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<String>,
    },
    ToolCall {
        id: ToolCallId,
        name: String,
        /// The text as the model wrote it. It should be JSON, but it can be broken.
        arguments: String,
    },
    /// Reasoning. `data` has the form of the protocol that made it. It is kept as it
    /// is and only that protocol can read it.
    Reasoning {
        data: Value,
        /// What a person can read of it. Empty when the provider gave no text.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        summary: String,
    },
}

impl Block {
    /// The private part of a hosted search follows the same storage and
    /// origin rules as reasoning. Keep the wire format readable by older clients.
    pub fn web_search(data: Value) -> Self {
        Self::Reasoning {
            data: serde_json::json!({"web_search": data}),
            summary: String::new(),
        }
    }

    pub fn web_search_data(&self) -> Option<&Value> {
        match self {
            Self::Reasoning { data, .. } => data.get("web_search"),
            _ => None,
        }
    }
}

/// A tool as the model sees it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// A JSON Schema.
    pub parameters: Value,
}

#[derive(Clone, Debug)]
pub struct LlmRequest {
    /// Gateways want a stable id for each conversation.
    pub session: SessionId,
    pub model: ModelId,
    pub system: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    /// Whether the agent allows web search on this call, even without a local tool.
    pub allow_web_search: bool,
    /// `None` leaves the choice to the provider. A level that the model does not list is
    /// not sent either.
    pub effort: Option<Effort>,
}

/// Progress of a web search executed by the provider, not the local agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchStatus {
    Starting,
    Searching,
    Completed,
    Failed,
}

/// What a call reports while it runs.
#[derive(Clone, Debug, PartialEq)]
pub enum LlmEvent {
    WebSearch {
        id: String,
        status: SearchStatus,
        query: Option<String>,
    },
    Text(String),
    /// A text delta with the provider's message phase.
    PhasedText {
        text: String,
        phase: String,
    },
    /// A part of the readable reasoning, see [`Block::Reasoning`].
    Reasoning(String),
    /// The call failed and starts again. The text and the reasoning so far are not
    /// part of the reply.
    Retry {
        error: String,
        wait: Duration,
    },
}

/// Takes the events of a call. It must not block.
#[derive(Clone)]
pub struct LlmSink(Arc<dyn Fn(LlmEvent) + Send + Sync>);

impl LlmSink {
    pub fn new(sink: impl Fn(LlmEvent) + Send + Sync + 'static) -> Self {
        Self(Arc::new(sink))
    }

    pub fn send(&self, event: LlmEvent) {
        (self.0)(event);
    }
}

impl fmt::Debug for LlmSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LlmSink")
    }
}

/// A whole reply.
#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    pub origin: Origin,
    pub content: Vec<Block>,
    pub stop: StopReason,
    pub usage: Usage,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopReason {
    /// The model finished, or it waits for tool results.
    Done,
    /// The reply was cut at the limit of output tokens.
    MaxTokens,
    /// The reply was cut for another reason, for example a content filter.
    Other(String),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct LlmError {
    pub kind: LlmErrorKind,
    pub message: String,
    pub retry_after: Option<Duration>,
}

impl LlmError {
    pub fn new(kind: LlmErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            retry_after: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LlmErrorKind {
    /// No provider, model or protocol plugin for this request.
    Unavailable,
    /// There is no key, or the provider refused it.
    Auth,
    /// The token was revoked. `llm-core` turns this into `Auth`, so only protocol
    /// plugins return it.
    Revoked,
    /// The history is longer than the model can take.
    ContextOverflow,
    /// The provider refused the request. The same request fails again.
    Refused,
    /// Too many requests, a problem of the server, or a lost connection. It can work
    /// the next time.
    Temporary,
}

#[async_trait]
pub trait Llm: Send + Sync {
    /// Calls a model and waits for the whole reply. The text goes to `sink` as it
    /// arrives. Temporary failures are tried again, see [`LlmEvent::Retry`].
    ///
    /// Dropping the returned future cancels the call.
    async fn call(&self, request: LlmRequest, sink: LlmSink) -> Result<Reply, LlmError>;

    /// The models of all providers. A provider whose list cannot be read is left out.
    async fn models(&self) -> Vec<ModelInfo>;

    /// The model for sessions and agents that do not name one.
    fn default_model(&self) -> Option<ModelId>;

    /// Every provider of the table.
    fn providers(&self) -> Vec<ProviderInfo>;

    /// Puts a key into the file `keys/<provider>` on this machine, or removes that file
    /// with `None`. The next call uses it. The key is in no log and in no return value.
    async fn set_api_key(&self, provider: ProviderId, key: Option<Secret>) -> Result<(), LlmError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Protocol {
    OpenaiChat,
    OpenaiResponses,
    AnthropicMessages,
}

impl fmt::Display for Protocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::OpenaiChat => "openai-chat",
            Self::OpenaiResponses => "openai-responses",
            Self::AnthropicMessages => "anthropic-messages",
        })
    }
}

/// One attempt of a call, for a protocol plugin. The reasoning that must not go to
/// this model is already gone from `messages`.
#[derive(Clone, Debug)]
pub struct ProtocolRequest {
    pub session: SessionId,
    /// Without a slash at the end.
    pub base_url: String,
    pub auth: AuthKind,
    pub secret: Secret,
    /// More headers, in lower case.
    pub headers: Vec<(String, String)>,
    /// The name of the model at the provider.
    pub model: String,
    /// The most tokens that the model can write, when that is known.
    pub max_output: Option<u64>,
    pub system: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    /// Offer the provider’s own search in place of a local `web_search` function.
    pub native_web_search: bool,
    /// The model list says that the model reasons. Then the request asks for the
    /// readable form of the reasoning. Models that do not reason can refuse that.
    pub reasoning: bool,
    /// A level that the model lists.
    pub effort: Option<Effort>,
}

/// What a protocol plugin returns. `llm-core` adds the origin.
#[derive(Clone, Debug, PartialEq)]
pub struct ProtocolReply {
    pub content: Vec<Block>,
    pub stop: StopReason,
    pub usage: Usage,
}

/// Makes one attempt. Text goes to the sink. When the plugin is unloaded, the call is
/// cancelled.
pub type ProtocolFn = Callback<(ProtocolRequest, LlmSink), Result<ProtocolReply, LlmError>>;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RegisterError {
    #[error("there is already a plugin for the protocol `{0}`")]
    Duplicate(Protocol),
    #[error(transparent)]
    Core(#[from] mh_core::Error),
}

/// The registry of the protocol plugins.
pub trait LlmProtocols: Send + Sync {
    /// The protocol is removed when the scope of `ctx` ends.
    fn register(
        &self,
        ctx: &Context,
        protocol: Protocol,
        run: ProtocolFn,
    ) -> Result<(), RegisterError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kind_of_a_picture_is_in_its_first_bytes() {
        let kind = |data: &str| {
            let image = Image {
                media_type: "image/whatever".into(),
                data: data.into(),
            };
            image.kind()
        };
        assert_eq!(kind("iVBORw0KGgoAAAANSUhEUgAAAIA"), Some("image/png"));
        assert_eq!(kind("/9j/4AAQSkZJRgABAQAASABIAAD"), Some("image/jpeg"));
        assert_eq!(kind("R0lGODlhgACAAPAAAAAAAP///yH5"), Some("image/gif"));
        assert_eq!(kind("R0lGODdhgACAAPAAAAAAAP///yH5"), Some("image/gif"));
        assert_eq!(kind("UklGRiQQAABXRUJQVlA4IBgA"), Some("image/webp"));
        // Another file in the same container, a document, and nothing.
        assert_eq!(kind("UklGRiQQAABXQVZFZm10IBAA"), None);
        assert_eq!(kind("JVBERi0xLjcK"), None);
        assert_eq!(kind(""), None);
        // The bytes are not in what a log gets.
        let image = Image {
            media_type: "image/png".into(),
            data: "iVBORw0KGgo".into(),
        };
        assert_eq!(format!("{image:?}"), "Image(image/png, 11 bytes of base64)");
    }
}
