use std::collections::HashSet;

use contract_agent::{
    AgentError, ApprovalId, ModelId, ModelInfo, QuestionId, SessionEvent, SessionItem, Timestamp,
    Usage,
};
use contract_remote::{LinkChanged, LinkState};
use ui_native_api::Followed;

/// What the status bar knows about the session on the screen.
#[derive(Default)]
pub struct Status {
    pub models: Vec<ModelInfo>,
    /// The model of the last reply.
    model: Option<ModelId>,
    /// The tokens of the last model call, which are the size of the context.
    context: u64,
    /// Of all turns that have ended.
    total: Usage,
    has_turns: bool,
    /// When the running turn started.
    running_since: Option<Timestamp>,
    /// The requests without an answer, and when the oldest of them came.
    asking: HashSet<ApprovalId>,
    /// The questions of the agent that have no reply yet.
    asked: HashSet<QuestionId>,
    asking_since: Option<Timestamp>,
}

impl Status {
    /// Returns whether something on the screen changed.
    pub fn apply(&mut self, item: Followed<SessionItem, AgentError>) -> bool {
        let event = match item {
            Followed::Start | Followed::Item(SessionItem::Reset) => {
                let models = std::mem::take(&mut self.models);
                *self = Self {
                    models,
                    ..Self::default()
                };
                return true;
            }
            Followed::Item(SessionItem::Durable { at, event, .. }) => (at, event),
            _ => return false,
        };
        let (at, event) = event;
        match event {
            SessionEvent::TurnStarted { .. } => self.running_since = Some(at),
            SessionEvent::ApprovalRequested { approval, .. } => {
                if !self.waits() {
                    self.asking_since = Some(at);
                }
                self.asking.insert(approval);
            }
            SessionEvent::ApprovalResolved { approval, .. } => {
                self.asking.remove(&approval);
            }
            SessionEvent::QuestionAsked { question, .. } => {
                if !self.waits() {
                    self.asking_since = Some(at);
                }
                self.asked.insert(question);
            }
            SessionEvent::QuestionAnswered { question, .. } => {
                self.asked.remove(&question);
            }
            SessionEvent::SessionCreated {
                model: Some(model), ..
            }
            | SessionEvent::ModelChanged {
                model: Some(model), ..
            } => self.model = Some(model),
            SessionEvent::AssistantMessage { origin, usage, .. } => {
                if let Some(origin) = origin {
                    self.model = Some(origin.model);
                }
                // The provider said nothing about a reply that was interrupted.
                if usage.input > 0 {
                    self.context = usage.input + usage.output;
                }
            }
            SessionEvent::TurnEnded { usage, .. } => {
                self.running_since = None;
                self.asking.clear();
                self.asked.clear();
                self.total = match self.has_turns {
                    true => self.total.plus(usage),
                    false => usage,
                };
                self.has_turns = true;
            }
            _ => return false,
        }
        true
    }

    /// Whether the text changes with the time.
    pub fn is_busy(&self) -> bool {
        self.running_since.is_some()
    }

    /// A request or a question waits for the user.
    pub fn waits(&self) -> bool {
        !self.asking.is_empty() || !self.asked.is_empty()
    }

    /// What the session does at this time, and for how long. A call that waits for the
    /// user is what matters most.
    pub fn doing(&self, now: Timestamp) -> Option<String> {
        let since = |from: Timestamp| clock(now.0.saturating_sub(from.0) / 1000);
        let started = self.running_since?;
        Some(match self.asking_since {
            Some(asked) if !self.asking.is_empty() => {
                format!("Waiting for approval \u{b7} {}", since(asked))
            }
            Some(asked) if !self.asked.is_empty() => {
                format!("Waiting for an answer \u{b7} {}", since(asked))
            }
            _ => format!("Working \u{b7} {}", since(started)),
        })
    }

    /// The full model name, context and price in the usage details.
    pub fn used(&self) -> Vec<String> {
        let mut parts = Vec::new();
        if let Some(model) = &self.model {
            parts.push(model.to_string());
        }
        if self.context > 0 {
            let info = self
                .models
                .iter()
                .find(|m| Some(&m.id) == self.model.as_ref());
            let used = short(self.context);
            parts.push(match info.and_then(|info| info.context_window) {
                Some(window) if window > 0 => format!("Context {used} of {}", short(window)),
                _ => format!("Context {used}"),
            });
        }
        if let Some(price) = self.cost() {
            parts.push(format!("{price} this session"));
        }
        parts
    }

    /// The session total is known only when every turn has a price.
    pub fn cost(&self) -> Option<String> {
        if !self.has_turns {
            return None;
        }
        let cost = self.total.cost?;
        Some(match cost.usd < 0.01 {
            true => format!("${:.3}", cost.usd),
            false => format!("${:.2}", cost.usd),
        })
    }
}

/// Minutes and seconds, like `0:42`.
fn clock(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// A number of tokens, like `68.1k` or `200k`.
fn short(tokens: u64) -> String {
    let (count, unit) = match tokens {
        0..1000 => return tokens.to_string(),
        1000..1_000_000 => (tokens as f64 / 1e3, "k"),
        _ => (tokens as f64 / 1e6, "M"),
    };
    let count = format!("{count:.1}");
    format!("{}{unit}", count.trim_end_matches(".0"))
}

pub fn link(link: &LinkChanged) -> String {
    // The server of the profile needs no name.
    let to = match link.connection.is_default() {
        true => String::new(),
        false => format!(" to {}", link.connection),
    };
    match &link.state {
        LinkState::Connected => format!("Connected{to}"),
        LinkState::Reconnecting { error, .. } => format!("Reconnecting{to}: {error}"),
        LinkState::Incompatible { client, server } => {
            format!("The server speaks version {server} of the protocol, and this mh {client}")
        }
    }
}

#[cfg(test)]
mod tests {
    use contract_agent::{Answer, RequestKey, ToolCall, ToolCallId, TurnId, TurnOutcome};
    use contract_llm::Cost;

    use super::*;

    #[test]
    fn a_session_with_two_turns() {
        let mut status = Status::default();
        let model: ModelId = "p/m".parse().unwrap();
        status.models = vec![ModelInfo {
            id: model.clone(),
            context_window: Some(200_000),
            efforts: Vec::new(),
            images: Some(Vec::new()),
        }];
        let mut event = |event| {
            let item = SessionItem::Durable {
                seq: 1,
                at: Timestamp(0),
                event,
            };
            assert!(status.apply(Followed::Item(item)));
        };
        event(SessionEvent::ModelChanged {
            model: Some(model),
            effort: None,
        });
        for (input, usd) in [(900, 0.5), (12_000, 0.25)] {
            let usage = Usage {
                input,
                output: 345,
                cost: Some(Cost { usd }),
                ..Usage::default()
            };
            event(SessionEvent::AssistantMessage {
                turn: TurnId::new("t"),
                reply: 0,
                origin: None,
                content: vec![],
                usage,
                incomplete: false,
            });
            event(SessionEvent::TurnEnded {
                turn: TurnId::new("t"),
                outcome: TurnOutcome::Completed,
                usage,
            });
        }
        assert_eq!(
            status.used(),
            ["p/m", "Context 12.3k of 200k", "$0.75 this session"]
        );
        assert_eq!(status.doing(Timestamp(0)), None);
        status.apply(Followed::Start);
        assert!(status.used().is_empty());
        assert_eq!(status.models.len(), 1);
    }

    #[test]
    fn what_the_session_does_and_for_how_long() {
        let mut status = Status::default();
        let at = |status: &mut Status, seconds: u64, event| {
            let item = SessionItem::Durable {
                seq: 1,
                at: Timestamp(seconds * 1000),
                event,
            };
            status.apply(Followed::Item(item));
        };
        let now = |status: &Status, seconds: u64| status.doing(Timestamp(seconds * 1000));
        let says = |text: &str| Some(text.to_string());
        let turn = TurnId::new("t");
        let ask = |id: &str| SessionEvent::ApprovalRequested {
            approval: ApprovalId::new(id),
            turn: TurnId::new("t"),
            call: ToolCall {
                id: ToolCallId::new("c"),
                name: "shell".into(),
                arguments: Default::default(),
            },
            parent: None,
            offers: Vec::new(),
        };
        let answer = |id: &str| SessionEvent::ApprovalResolved {
            approval: ApprovalId::new(id),
            answer: Answer::approve(),
        };
        let started = SessionEvent::TurnStarted {
            turn: turn.clone(),
            key: RequestKey("k".into()),
        };
        at(&mut status, 100, started);
        at(&mut status, 110, ask("a"));
        at(&mut status, 120, ask("b"));
        at(&mut status, 125, answer("a"));
        // The oldest request counts, as long as one has no answer.
        assert_eq!(now(&status, 152), says("Waiting for approval \u{b7} 0:42"));
        assert!(status.is_busy());
        at(&mut status, 153, answer("b"));
        assert_eq!(now(&status, 225), says("Working \u{b7} 2:05"));
        // A clock of the agent that is ahead does not make a time before zero.
        assert_eq!(now(&status, 0), says("Working \u{b7} 0:00"));
        let ended = SessionEvent::TurnEnded {
            turn,
            outcome: TurnOutcome::Completed,
            usage: Usage::default(),
        };
        at(&mut status, 230, ended);
        assert_eq!(now(&status, 231), None);
        assert!(!status.is_busy());
    }
}
