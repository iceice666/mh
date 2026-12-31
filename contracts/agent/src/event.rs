use std::path::PathBuf;

use contract_llm::{Block, Effort, ModelId, Origin, Usage};
use contract_session::{
    AgentId, ApprovalId, NewEvent, QuestionId, QueuedId, Seq, SessionId, ToolCallId, TurnId,
};
use contract_tools::{Mode, Rule, ToolCall, ToolOutput};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Answer, ForkPoint, ParentTurn, Question, Reply, RequestKey, UserInput};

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
        #[serde(default)]
        effort: Option<Effort>,
        #[serde(default)]
        mode: Mode,
        /// `None` is `cwd`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<PathBuf>,
        /// The events after this one are copies, up to the place of the fork. Their
        /// content is the one of the first session, and their `seq` is new.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        forked_from: Option<ForkPoint>,
    },
    UserMessage {
        input: UserInput,
        /// The input waited in the queue under this id.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        queued: Option<QueuedId>,
    },
    /// Written together with the `UserMessage` before it. For an input from the queue,
    /// `key` is the one of the `prompt` that put it there.
    TurnStarted {
        turn: TurnId,
        key: RequestKey,
    },
    ModelChanged {
        model: Option<ModelId>,
        #[serde(default)]
        effort: Option<Effort>,
    },
    ModeChanged {
        mode: Mode,
    },
    /// `None` goes back to the start of the first user message.
    SessionRenamed {
        title: Option<String>,
        by: RenamedBy,
    },
    SessionArchived {
        archived: bool,
    },
    /// An input waits for the running turn. It is still waiting as long as no
    /// `UserMessage` and no `InputUnqueued` names it.
    InputQueued {
        queued: QueuedId,
        input: UserInput,
        key: RequestKey,
        how: QueueKind,
    },
    InputUnqueued {
        queued: QueuedId,
        reason: UnqueueReason,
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
        /// The rules that the answer can keep.
        #[serde(default)]
        offers: Vec<Rule>,
    },
    ApprovalResolved {
        approval: ApprovalId,
        answer: Answer,
    },
    /// The agent wants to know something from the user. Each one has a
    /// `QuestionAnswered` after it, at the latest when its turn ends.
    QuestionAsked {
        question: QuestionId,
        turn: TurnId,
        ask: Question,
    },
    QuestionAnswered {
        question: QuestionId,
        reply: Reply,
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
    /// A summary takes the place of the start of the history, in what the model gets.
    /// The log keeps everything.
    Compacted {
        #[serde(default)]
        summary: String,
        /// The last event that the summary is about.
        #[serde(default)]
        covers: Seq,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome {
    Completed,
    Cancelled { reason: String },
    Failed { reason: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenamedBy {
    User,
    /// A title that a model wrote. It never replaces one of the user.
    Model,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueKind {
    Queue,
    Steer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnqueueReason {
    /// The user took it out.
    User,
    /// The turn was cancelled or failed, so nothing starts the next one.
    TurnStopped,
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
    /// Hosted search IDs are scoped to a single attempt.
    WebSearch {
        turn: TurnId,
        reply: u32,
        attempt: u32,
        id: String,
        status: contract_llm::SearchStatus,
        query: Option<String>,
    },
    AssistantDelta {
        turn: TurnId,
        reply: u32,
        attempt: u32,
        /// Where `text` starts, in bytes, in the text of this attempt.
        offset: u64,
        text: String,
        /// The provider's message phase, when available.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<String>,
    },
    ToolProgress {
        turn: TurnId,
        call: ToolCallId,
        text: String,
    },
    /// A part of the readable reasoning of a reply. `reply`, `attempt` and `offset` are
    /// like those of `AssistantDelta`, and count the reasoning on its own.
    ReasoningDelta {
        turn: TurnId,
        reply: u32,
        attempt: u32,
        offset: u64,
        text: String,
    },
    /// A model call failed and starts again after a wait. `attempt` is the next one.
    Retrying {
        turn: TurnId,
        reply: u32,
        attempt: u32,
        error: String,
        wait_ms: u64,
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
    pub const MODE_CHANGED: &str = "mode_changed";
    pub const SESSION_RENAMED: &str = "session_renamed";
    pub const SESSION_ARCHIVED: &str = "session_archived";
    pub const INPUT_QUEUED: &str = "input_queued";
    pub const INPUT_UNQUEUED: &str = "input_unqueued";
    pub const APPROVAL_RESOLVED: &str = "approval_resolved";
    pub const TURN_ENDED: &str = "turn_ended";

    pub const QUESTION_ANSWERED: &str = "question_answered";

    const KINDS: [&str; 19] = [
        Self::SESSION_CREATED,
        Self::USER_MESSAGE,
        Self::TURN_STARTED,
        Self::MODEL_CHANGED,
        Self::MODE_CHANGED,
        Self::SESSION_RENAMED,
        Self::SESSION_ARCHIVED,
        Self::INPUT_QUEUED,
        Self::INPUT_UNQUEUED,
        "assistant_message",
        "approval_requested",
        Self::APPROVAL_RESOLVED,
        "question_asked",
        Self::QUESTION_ANSWERED,
        "tool_result",
        "child_session_started",
        "child_session_ended",
        Self::TURN_ENDED,
        "compacted",
    ];

    /// What the user or the model said in this event. The search finds a session by
    /// it. Calls of tools and thoughts are not a part of it.
    fn text(&self) -> Option<String> {
        let text = match self {
            Self::UserMessage { input, .. } => input.text.clone(),
            Self::AssistantMessage { content, .. } => {
                let texts = content.iter().filter_map(|block| match block {
                    Block::Text { text, .. } if !text.is_empty() => Some(text.as_str()),
                    _ => None,
                });
                texts.collect::<Vec<_>>().join("\n")
            }
            _ => return None,
        };
        Some(text).filter(|text| !text.trim().is_empty())
    }

    pub fn to_new(&self) -> NewEvent {
        let value = serde_json::to_value(self).expect("session events are plain data");
        match value {
            Value::Object(mut map) => NewEvent {
                kind: match map.remove("kind") {
                    Some(Value::String(kind)) => kind,
                    _ => unreachable!("the enum is tagged with `kind`"),
                },
                json: map.remove("data").unwrap_or(Value::Null),
                text: self.text(),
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
    use crate::{Remember, RuleScope};

    #[test]
    fn events_survive_the_log() {
        let turn = TurnId::new("t");
        let rule = Rule {
            tool: "shell".into(),
            prefix: Some("cargo test".into()),
        };
        let all = [
            SessionEvent::SessionCreated {
                key: RequestKey("k".into()),
                agent: AgentId::new("default"),
                model: Some("p/m/x".parse().unwrap()),
                parent: None,
                cwd: "/tmp".into(),
                cwd_is_default: true,
                effort: Some(Effort("high".into())),
                mode: Mode::AcceptEdits,
                project: Some("/repo".into()),
                forked_from: Some(ForkPoint {
                    session: SessionId::new("first"),
                    seq: 12,
                }),
            },
            SessionEvent::UserMessage {
                input: UserInput::new("hi"),
                queued: Some(QueuedId::new("q")),
            },
            SessionEvent::TurnStarted {
                turn: turn.clone(),
                key: RequestKey("k".into()),
            },
            SessionEvent::ModelChanged {
                model: None,
                effort: Some(Effort("low".into())),
            },
            SessionEvent::ModeChanged { mode: Mode::Full },
            SessionEvent::SessionRenamed {
                title: Some("a name".into()),
                by: RenamedBy::User,
            },
            SessionEvent::SessionArchived { archived: true },
            SessionEvent::InputQueued {
                queued: QueuedId::new("q"),
                input: UserInput::new("then"),
                key: RequestKey("k2".into()),
                how: QueueKind::Steer,
            },
            SessionEvent::InputUnqueued {
                queued: QueuedId::new("q"),
                reason: UnqueueReason::TurnStopped,
            },
            SessionEvent::AssistantMessage {
                turn: turn.clone(),
                reply: 0,
                origin: None,
                content: vec![Block::Reasoning {
                    data: json!({"type": "reasoning"}),
                    summary: "It thought.".into(),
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
                offers: vec![rule.clone()],
            },
            SessionEvent::ApprovalResolved {
                approval: ApprovalId::new("a"),
                answer: Answer::Approve {
                    remember: Some(Remember {
                        rule,
                        scope: RuleScope::Directory,
                    }),
                },
            },
            SessionEvent::QuestionAsked {
                question: QuestionId::new("q"),
                turn: turn.clone(),
                ask: Question {
                    text: "Which one?".into(),
                    options: vec![crate::QuestionOption {
                        label: "this one".into(),
                        description: None,
                    }],
                    multiple: true,
                },
            },
            SessionEvent::QuestionAnswered {
                question: QuestionId::new("q"),
                reply: Reply::Options(vec![0]),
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
            SessionEvent::Compacted {
                summary: "so far".into(),
                covers: 7,
            },
        ];
        assert_eq!(all.len(), SessionEvent::KINDS.len());
        for (event, kind) in all.iter().zip(SessionEvent::KINDS) {
            let stored = event.to_new();
            assert_eq!(stored.kind, kind);
            let back = SessionEvent::from_stored(&stored.kind, stored.json).unwrap();
            assert_eq!(back.as_ref(), Some(event));
        }
    }

    /// The events of the first version have fewer fields, and an answer was only a name.
    #[test]
    fn an_older_log_can_still_be_read() {
        let read = |kind: &str, json: Value| SessionEvent::from_stored(kind, json).unwrap();
        let created = json!({"key": "k", "agent": "default", "cwd": "/tmp"});
        assert_eq!(
            read("session_created", created),
            Some(SessionEvent::SessionCreated {
                key: RequestKey("k".into()),
                agent: AgentId::new("default"),
                model: None,
                parent: None,
                cwd: "/tmp".into(),
                cwd_is_default: false,
                effort: None,
                mode: Mode::Ask,
                project: None,
                forked_from: None,
            })
        );
        assert_eq!(
            read("user_message", json!({"input": {"text": "hi"}})),
            Some(SessionEvent::UserMessage {
                input: UserInput::new("hi"),
                queued: None,
            })
        );
        for (answer, expected) in [
            (json!("approve"), Answer::approve()),
            (json!("reject"), Answer::reject()),
            (json!({"approve": {}}), Answer::approve()),
            (
                json!({"reject": {"note": "use rg"}}),
                Answer::Reject {
                    note: Some("use rg".into()),
                },
            ),
        ] {
            assert_eq!(
                read(
                    "approval_resolved",
                    json!({"approval": "a", "answer": answer})
                ),
                Some(SessionEvent::ApprovalResolved {
                    approval: ApprovalId::new("a"),
                    answer: expected,
                })
            );
        }
        let reasoning =
            json!({"turn": "t", "reply": 0, "content": [{"type": "reasoning", "data": 1}]});
        let Some(SessionEvent::AssistantMessage { content, .. }) =
            read("assistant_message", reasoning)
        else {
            panic!("not a reply");
        };
        assert_eq!(
            content,
            [Block::Reasoning {
                data: json!(1),
                summary: String::new(),
            }]
        );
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
