//! The plan of a session: the steps that the model gave with its last `update_plan`.
//! There is no event for it. The arguments of the call are the plan.

use contract_agent::{SessionEvent, SessionId, SubsessionOutcome, TurnOutcome};
use contract_llm::Block;
use serde::Deserialize;

/// The name of the tool of `tool-plan`. This plugin does not know whether it is there.
const UPDATE_PLAN: &str = "update_plan";

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Step {
    pub text: String,
    pub status: Status,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    InProgress,
    Done,
}

impl Status {
    /// The sign before the step, and the word for somebody who cannot see it.
    pub fn shown(self) -> (&'static str, &'static str) {
        match self {
            Self::Pending => ("\u{25cb}", "To do"),
            Self::InProgress => ("\u{25b6}", "In progress"),
            Self::Done => ("\u{2713}", "Done"),
        }
    }
}

#[derive(Deserialize)]
struct Steps {
    steps: Vec<Step>,
}

/// A task that the agent gave to another agent, in a session of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    pub session: SessionId,
    pub agent: String,
    /// How it ended. `None` while it runs.
    pub end: Option<String>,
}

/// What the panel shows of one session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Work {
    pub steps: Vec<Step>,
    pub tasks: Vec<Task>,
}

impl Work {
    /// Takes an event of the session. Returns whether something changed.
    pub fn apply(&mut self, event: &SessionEvent) -> bool {
        match event {
            SessionEvent::AssistantMessage { content, .. } => {
                // The last call of a reply counts. A call with other arguments than the
                // tool takes changes nothing: the tool refused it too.
                let mut plans = content.iter().filter_map(|block| match block {
                    Block::ToolCall {
                        name, arguments, ..
                    } if name == UPDATE_PLAN => serde_json::from_str::<Steps>(arguments).ok(),
                    _ => None,
                });
                match plans.next_back() {
                    Some(plan) => self.steps = plan.steps,
                    None => return false,
                }
            }
            SessionEvent::ChildSessionStarted { session, agent, .. } => self.tasks.push(Task {
                session: session.clone(),
                agent: agent.to_string(),
                end: None,
            }),
            SessionEvent::ChildSessionEnded { session, outcome } => {
                let end = match outcome {
                    SubsessionOutcome::Turn(TurnOutcome::Completed) => "done".to_string(),
                    SubsessionOutcome::Turn(TurnOutcome::Cancelled { .. }) => "stopped".to_string(),
                    SubsessionOutcome::Turn(TurnOutcome::Failed { .. }) => "failed".to_string(),
                    _ => "not used".to_string(),
                };
                match self.tasks.iter_mut().find(|task| task.session == *session) {
                    Some(task) => task.end = Some(end),
                    None => return false,
                }
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use contract_agent::{AgentId, ToolCallId, TurnId, Usage};
    use serde_json::json;

    use super::*;

    fn reply(calls: Vec<(&str, serde_json::Value)>) -> SessionEvent {
        let content = calls.into_iter().map(|(name, arguments)| Block::ToolCall {
            id: ToolCallId::new("c"),
            name: name.to_string(),
            arguments: arguments.to_string(),
        });
        SessionEvent::AssistantMessage {
            turn: TurnId::new("t"),
            reply: 0,
            origin: None,
            content: content.collect(),
            usage: Usage::default(),
            incomplete: false,
        }
    }

    #[test]
    fn the_last_list_of_the_model_is_the_plan() {
        let mut work = Work::default();
        let first = json!({"steps": [
            {"text": "Read", "status": "in_progress"},
            {"text": "Change", "status": "pending"},
        ]});
        let second = json!({"steps": [
            {"text": "Read", "status": "done"},
            {"text": "Change", "status": "in_progress"},
        ]});
        assert!(work.apply(&reply(vec![("update_plan", first)])));
        assert_eq!(work.steps[0].status, Status::InProgress);
        // Two calls in one reply, and one that the tool would refuse.
        let broken = json!({"steps": [{"text": "x", "status": "soon"}]});
        let calls = vec![("update_plan", second), ("read_file", json!({"path": "a"}))];
        assert!(work.apply(&reply(calls)));
        assert!(!work.apply(&reply(vec![("update_plan", broken)])));
        let shown: Vec<_> = work
            .steps
            .iter()
            .map(|s| (s.text.as_str(), s.status))
            .collect();
        assert_eq!(
            shown,
            [("Read", Status::Done), ("Change", Status::InProgress)]
        );
        assert!(!work.apply(&reply(vec![("shell", json!({}))])));
    }

    #[test]
    fn the_tasks_for_other_agents() {
        let mut work = Work::default();
        let child = SessionId::new("child");
        work.apply(&SessionEvent::ChildSessionStarted {
            session: child.clone(),
            agent: AgentId::new("explore"),
            turn: TurnId::new("t"),
        });
        assert_eq!(
            (work.tasks[0].agent.as_str(), &work.tasks[0].end),
            ("explore", &None)
        );
        work.apply(&SessionEvent::ChildSessionEnded {
            session: child,
            outcome: SubsessionOutcome::Turn(TurnOutcome::Completed),
        });
        assert_eq!(work.tasks[0].end.as_deref(), Some("done"));
    }
}
