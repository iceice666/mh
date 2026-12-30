use std::path::PathBuf;

use contract_llm::{Block, ModelId, Origin, Usage};
use contract_session::{AgentId, ApprovalId, NewEvent, SessionId, ToolCallId, TurnId};
use contract_tools::{ToolCall, ToolOutput};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Answer, ParentTurn, RequestKey, UserInput};

/// An event in the log. New kinds and new fields with a default value are compatible
/// changes. Everything else needs a migration of the database.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum SessionEvent {
    SessionCreated {
        key: RequestKey,
        agent: AgentId,
        #[serde(default)]
        model: Option<ModelId>,
        #[serde(default)]
        parent: Option<ParentTurn>,
        cwd: PathBuf,
        /// The request named no directory, so `cwd` is the default of the server.
        #[serde(default)]
        cwd_is_default: bool,
    },
    UserMessage {
        input: UserInput,
    },
    /// Written together with the `UserMessage` before it.
    TurnStarted {
        turn: TurnId,
        key: RequestKey,
    },
    ModelChanged {
        model: Option<ModelId>,
    },
    AssistantMessage {
        turn: TurnId,
        /// Counts the replies of the turn from 0.
        reply: u32,
        #[serde(default)]
        origin: Option<Origin>,
        content: Vec<Block>,
        #[serde(default)]
        usage: Usage,
        /// The reply was interrupted. Only its text is here.
        #[serde(default)]
        incomplete: bool,
    },
    ApprovalRequested {
        approval: ApprovalId,
        turn: TurnId,
        call: ToolCall,
        #[serde(default)]
        parent: Option<ToolCallId>,
    },
    ApprovalResolved {
        approval: ApprovalId,
        answer: Answer,
    },
    ToolResult {
        turn: TurnId,
        call: ToolCallId,
        output: ToolOutput,
    },
    ChildSessionStarted {
        session: SessionId,
        agent: AgentId,
        turn: TurnId,
    },
    ChildSessionEnded {
        session: SessionId,
        outcome: SubsessionOutcome,
    },
    TurnEnded {
        turn: TurnId,
        outcome: TurnOutcome,
        #[serde(default)]
        usage: Usage,
    },
    /// Reserved. Nothing writes it yet.
    Compacted {},
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome {
    Completed,
    Cancelled { reason: String },
    Failed { reason: String },
}

/// How a child session ended: the outcome of its last turn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubsessionOutcome {
    /// It never got a prompt.
    Unused,
    Turn(TurnOutcome),
}

/// An event that goes only to the subscribers of the moment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveEvent {
    AssistantDelta {
        turn: TurnId,
        reply: u32,
        attempt: u32,
        /// Where `text` starts, in bytes, in the text of this attempt.
        offset: u64,
        text: String,
    },
    ToolProgress {
        turn: TurnId,
        call: ToolCallId,
        text: String,
    },
}

#[derive(Debug, thiserror::Error)]
#[error("the log has a broken `{kind}` event: {error}")]
pub struct InvalidEvent {
    kind: String,
    error: serde_json::Error,
}

impl SessionEvent {
    pub const SESSION_CREATED: &str = "session_created";
    pub const USER_MESSAGE: &str = "user_message";
    pub const TURN_STARTED: &str = "turn_started";
    pub const MODEL_CHANGED: &str = "model_changed";
    pub const APPROVAL_RESOLVED: &str = "approval_resolved";
    pub const TURN_ENDED: &str = "turn_ended";

    const KINDS: [&str; 12] = [
        Self::SESSION_CREATED,
        Self::USER_MESSAGE,
        Self::TURN_STARTED,
        Self::MODEL_CHANGED,
        "assistant_message",
        "approval_requested",
        Self::APPROVAL_RESOLVED,
        "tool_result",
        "child_session_started",
        "child_session_ended",
        Self::TURN_ENDED,
        "compacted",
    ];

    pub fn to_new(&self) -> NewEvent {
        let value = serde_json::to_value(self).expect("session events are plain data");
        match value {
            Value::Object(mut map) => NewEvent {
                kind: match map.remove("kind") {
                    Some(Value::String(kind)) => kind,
                    _ => unreachable!("the enum is tagged with `kind`"),
                },
                json: map.remove("data").unwrap_or(Value::Null),
            },
            _ => unreachable!("the enum is adjacently tagged"),
        }
    }

    /// `None` for a kind that this version does not know.
    pub fn from_stored(kind: &str, json: Value) -> Result<Option<Self>, InvalidEvent> {
        if !Self::KINDS.contains(&kind) {
            return Ok(None);
        }
        serde_json::from_value(json!({"kind": kind, "data": json}))
            .map(Some)
            .map_err(|error| InvalidEvent {
                kind: kind.to_string(),
                error,
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_survive_the_log() {
        let turn = TurnId::new("t");
        let all = [
            SessionEvent::SessionCreated {
                key: RequestKey("k".into()),
                agent: AgentId::new("default"),
                model: Some("p/m/x".parse().unwrap()),
                parent: None,
                cwd: "/tmp".into(),
                cwd_is_default: true,
            },
            SessionEvent::UserMessage {
                input: UserInput { text: "hi".into() },
            },
            SessionEvent::TurnStarted {
                turn: turn.clone(),
                key: RequestKey("k".into()),
            },
            SessionEvent::ModelChanged { model: None },
            SessionEvent::AssistantMessage {
                turn: turn.clone(),
                reply: 0,
                origin: None,
                content: vec![Block::Reasoning {
                    data: json!({"type": "reasoning"}),
                }],
                usage: Usage::default(),
                incomplete: false,
            },
            SessionEvent::ApprovalRequested {
                approval: ApprovalId::new("a"),
                turn: turn.clone(),
                call: ToolCall {
                    id: ToolCallId::new("c"),
                    name: "x".into(),
                    arguments: json!({}),
                },
                parent: None,
            },
            SessionEvent::ApprovalResolved {
                approval: ApprovalId::new("a"),
                answer: Answer::Reject,
            },
            SessionEvent::ToolResult {
                turn: turn.clone(),
                call: ToolCallId::new("c"),
                output: ToolOutput::error("no"),
            },
            SessionEvent::ChildSessionStarted {
                session: SessionId::new("s"),
                agent: AgentId::new("default"),
                turn: turn.clone(),
            },
            SessionEvent::ChildSessionEnded {
                session: SessionId::new("s"),
                outcome: SubsessionOutcome::Turn(TurnOutcome::Completed),
            },
            SessionEvent::TurnEnded {
                turn,
                outcome: TurnOutcome::Failed { reason: "x".into() },
                usage: Usage::default(),
            },
            SessionEvent::Compacted {},
        ];
        assert_eq!(all.len(), SessionEvent::KINDS.len());
        for (event, kind) in all.iter().zip(SessionEvent::KINDS) {
            let stored = event.to_new();
            assert_eq!(stored.kind, kind);
            let back = SessionEvent::from_stored(&stored.kind, stored.json).unwrap();
            assert_eq!(back.as_ref(), Some(event));
        }
    }

    #[test]
    fn an_unknown_kind_is_not_an_error() {
        assert!(matches!(
            SessionEvent::from_stored("from_the_future", json!({"x": 1})),
            Ok(None)
        ));
        assert!(SessionEvent::from_stored("turn_ended", json!({"x": 1})).is_err());
    }
}
