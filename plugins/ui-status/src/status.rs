use contract_agent::{AgentError, ModelId, ModelInfo, SessionEvent, SessionItem, Usage};
use contract_remote::LinkChanged;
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
            Followed::Item(SessionItem::Durable { event, .. }) => event,
            _ => return false,
        };
        match event {
            SessionEvent::SessionCreated {
                model: Some(model), ..
            }
            | SessionEvent::ModelChanged { model: Some(model) } => self.model = Some(model),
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

    /// The texts from left to right.
    pub fn parts(&self) -> Vec<String> {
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
                Some(window) if window > 0 => {
                    let percent = self.context * 100 / window;
                    format!("Context {used} of {} ({percent}%)", short(window))
                }
                _ => format!("Context {used}"),
            });
        }
        // Without a price there is nothing true to say.
        if self.has_turns
            && let Some(cost) = self.total.cost
        {
            parts.push(format!("${:.3}", cost.usd));
        }
        parts
    }
}

fn short(tokens: u64) -> String {
    match tokens {
        0..1000 => tokens.to_string(),
        1000..1_000_000 => format!("{:.1}k", tokens as f64 / 1e3),
        _ => format!("{:.1}M", tokens as f64 / 1e6),
    }
}

pub fn link(link: &LinkChanged) -> String {
    match link {
        LinkChanged::Connected => "Connected".to_string(),
        LinkChanged::Reconnecting { error, .. } => format!("Reconnecting: {error}"),
        LinkChanged::Incompatible { client, server } => {
            format!("The server speaks version {server} of the protocol, and this mh {client}")
        }
    }
}

#[cfg(test)]
mod tests {
    use contract_agent::{TurnId, TurnOutcome};
    use contract_llm::Cost;

    use super::*;

    #[test]
    fn a_session_with_two_turns() {
        let mut status = Status::default();
        let model: ModelId = "p/m".parse().unwrap();
        status.models = vec![ModelInfo {
            id: model.clone(),
            context_window: Some(200_000),
        }];
        let mut event = |event| {
            let item = SessionItem::Durable { seq: 1, event };
            assert!(status.apply(Followed::Item(item)));
        };
        event(SessionEvent::ModelChanged { model: Some(model) });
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
            status.parts(),
            ["p/m", "Context 12.3k of 200.0k (6%)", "$0.750"]
        );
        status.apply(Followed::Start);
        assert!(status.parts().is_empty());
        assert_eq!(status.models.len(), 1);
    }
}
