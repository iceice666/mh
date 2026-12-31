use std::fmt::Display;

use contract_agent::AgentError;
use contract_auth::AuthError;
use contract_terminal::TerminalError;
use contract_tools::JobError;
use contract_ui::UiError;
use contract_workspace::WorkspaceError;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// From the client.
#[derive(Debug, Serialize, Deserialize)]
pub struct Request<P = Value> {
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: P,
}

/// From the server.
#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ServerMessage<T = Value> {
    Result { id: u64, result: T },
    Error { id: u64, error: WireError },
    Event { sub: u64, event: T },
    End { sub: u64, end: String },
}

/// Codes that belong to the protocol and not to a contract. `NOT_EXPORTED` and
/// `TOO_LARGE` are spelled like the errors of the contracts, so they become those.
pub mod code {
    pub const NOT_EXPORTED: &str = "not_exported";
    pub const TOO_LARGE: &str = "too_large";
    pub const UNKNOWN_METHOD: &str = "unknown_method";
    pub const INVALID_PARAMS: &str = "invalid_params";
    pub const TOO_MANY: &str = "too_many_requests";
    /// A subscription ends because the Service ended it.
    pub const CLOSED: &str = "closed";
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WireError {
    /// The name of the variant of the error type.
    pub code: String,
    pub message: String,
    /// What the variant holds.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub data: Value,
}

/// The error of a contract that works over a connection.
pub trait RemoteError: Display + Serialize + DeserializeOwned + Send {
    fn transport(message: String) -> Self;
    /// The same call can work after the next connection.
    fn is_transport(&self) -> bool;
}

impl RemoteError for AgentError {
    fn transport(message: String) -> Self {
        Self::Transport(message)
    }

    fn is_transport(&self) -> bool {
        matches!(self, Self::Transport(_))
    }
}

impl RemoteError for AuthError {
    fn transport(message: String) -> Self {
        Self::Transport(message)
    }

    fn is_transport(&self) -> bool {
        matches!(self, Self::Transport(_))
    }
}

impl RemoteError for JobError {
    fn transport(message: String) -> Self {
        Self::Transport(message)
    }

    fn is_transport(&self) -> bool {
        matches!(self, Self::Transport(_))
    }
}

impl RemoteError for UiError {
    fn transport(message: String) -> Self {
        Self::Transport(message)
    }

    fn is_transport(&self) -> bool {
        matches!(self, Self::Transport(_))
    }
}

impl RemoteError for WorkspaceError {
    fn transport(message: String) -> Self {
        Self::Transport(message)
    }

    fn is_transport(&self) -> bool {
        matches!(self, Self::Transport(_))
    }
}

impl RemoteError for TerminalError {
    fn transport(message: String) -> Self {
        Self::Transport(message)
    }

    fn is_transport(&self) -> bool {
        matches!(self, Self::Transport(_))
    }
}

impl WireError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
            data: Value::Null,
        }
    }

    pub fn not_exported(service: &str) -> Self {
        Self {
            data: service.into(),
            ..Self::new(
                code::NOT_EXPORTED,
                format!("the server does not export `{service}`"),
            )
        }
    }

    pub fn too_large() -> Self {
        let message = format!("the message is larger than {} bytes", crate::MAX_MESSAGE);
        Self::new(code::TOO_LARGE, message)
    }

    /// An error type of a contract is an enum, so serde writes it as `"code"` or as
    /// `{"code": data}`.
    pub fn from_error<E: RemoteError>(error: &E) -> Self {
        let message = error.to_string();
        let (code, data) = match serde_json::to_value(error) {
            Ok(Value::String(code)) => (code, Value::Null),
            Ok(Value::Object(map)) => match map.into_iter().next() {
                Some(entry) => entry,
                None => ("unknown".to_string(), Value::Null),
            },
            _ => ("unknown".to_string(), Value::Null),
        };
        Self {
            code,
            message,
            data,
        }
    }

    /// An error that the contract does not know is one of the transport.
    pub fn into_error<E: RemoteError>(self) -> E {
        let value = match self.data {
            Value::Null => Value::String(self.code),
            data => Value::Object([(self.code, data)].into_iter().collect()),
        };
        serde_json::from_value(value).unwrap_or_else(|_| E::transport(self.message))
    }
}

#[cfg(test)]
mod tests {
    use contract_agent::{AgentId, Answer, Effort};
    use contract_auth::{HostId, ProviderId};
    use serde_json::json;

    use super::*;

    fn back<E: RemoteError>(error: &E) -> E {
        let text = serde_json::to_string(&WireError::from_error(error)).unwrap();
        serde_json::from_str::<WireError>(&text)
            .unwrap()
            .into_error()
    }

    #[test]
    fn errors_survive_the_connection() {
        for error in [
            AgentError::SessionBusy,
            AgentError::NotFound("session".into()),
            AgentError::AgentUnavailable(AgentId::new("a")),
            AgentError::AlreadyResolved(Answer::Reject {
                note: Some("use rg".into()),
            }),
            AgentError::CursorAhead,
            AgentError::QueueFull,
            AgentError::Unqueued,
            AgentError::InvalidEffort(Effort("max".into())),
            AgentError::InvalidAnswer("why".into()),
            AgentError::InvalidTitle("why".into()),
            AgentError::Refused("why".into()),
        ] {
            assert_eq!(back(&error), error);
        }
        for error in [
            AuthError::Older,
            AuthError::WrongHost(HostId("h".into())),
            AuthError::SignInAgain(ProviderId::new("openai")),
        ] {
            assert_eq!(back(&error), error);
        }
        for error in [UiError::NotFound, UiError::Failed("why".into())] {
            assert_eq!(back(&error), error);
        }
        for error in [
            JobError::NotFound,
            JobError::NotExported("tools.jobs".into()),
            JobError::Transport("why".into()),
        ] {
            assert_eq!(back(&error), error);
        }
        let error = WireError::from_error(&AgentError::SessionBusy);
        assert_eq!(error.code, "session_busy");
    }

    #[test]
    fn errors_of_the_protocol() {
        let error: AuthError = WireError::not_exported("auth.service").into_error();
        assert_eq!(error, AuthError::NotExported("auth.service".into()));
        let error: AgentError = WireError::too_large().into_error();
        assert_eq!(error, AgentError::TooLarge);
        let error: AgentError = WireError::new("from_the_future", "why").into_error();
        assert_eq!(error, AgentError::Transport("why".into()));
    }

    #[test]
    fn a_result_without_a_value_is_a_result() {
        let read = |value: Value| serde_json::from_value::<ServerMessage>(value).unwrap();
        assert!(matches!(
            read(json!({"id": 1, "result": null})),
            ServerMessage::Result { id: 1, .. }
        ));
        assert!(matches!(
            read(json!({"id": 1, "error": {"code": "x", "message": "y"}})),
            ServerMessage::Error { id: 1, .. }
        ));
        assert!(matches!(
            read(json!({"sub": 1, "event": {}})),
            ServerMessage::Event { sub: 1, .. }
        ));
        assert!(matches!(
            read(json!({"sub": 1, "end": "closed"})),
            ServerMessage::End { sub: 1, .. }
        ));
    }
}
