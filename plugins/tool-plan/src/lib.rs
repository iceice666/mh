//! `update_plan` and `propose_plan`, and what the model is told in plan mode.
//!
//! In plan mode nothing can be changed: `approval-default` rejects every call with an
//! effect. The model reads, asks, and proposes a plan. When the user accepts it, the
//! mode changes, and the same turn goes on with the work.

use std::sync::Arc;

use contract_agent::{
    AgentService, ContextBuild, Message, Mode, Question, QuestionOption, Questions, Reply,
};
use contract_tools::{Effect, ToolCall, ToolCx, ToolDef, ToolOutput, ToolRegistry};
use mh_core::{Context, Intercept, Manifest, Plugin, async_trait};
use serde::Deserialize;
use serde_json::json;

pub const UPDATE_PLAN: &str = "update_plan";
pub const PROPOSE_PLAN: &str = "propose_plan";

/// More steps than this are not a list that somebody follows.
const MAX_STEPS: usize = 50;

/// What the model reads at the end of each request in plan mode.
const IN_PLAN_MODE: &str = "The session is in plan mode. You cannot change anything now: \
    every call that changes a file or runs a command is rejected. Read what you need, and \
    ask the user with `ask_user` when something is not clear. Then call `propose_plan` \
    with the whole plan. The user decides there whether the work starts.";

/// The three things that the user can do with a plan, in this order.
const CHOICES: [(&str, &str); 3] = [
    (
        "Start, and ask before each change",
        "The agent asks before it changes a file or runs a command.",
    ),
    (
        "Start, and do not ask for changes of files",
        "The agent asks only before it runs a command.",
    ),
    (
        "Go on with the plan",
        "Nothing is changed. Write what the plan should have.",
    ),
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Steps {
    steps: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    text: String,
    status: Status,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Status {
    Pending,
    InProgress,
    Done,
}

/// What the model hears about its list, or why the list cannot be used.
fn updated(steps: &Steps) -> Result<String, String> {
    let steps = &steps.steps;
    if steps.len() > MAX_STEPS {
        return Err(format!("a plan has {MAX_STEPS} steps at most"));
    }
    if steps.iter().any(|step| step.text.trim().is_empty()) {
        return Err("a step has no text".to_string());
    }
    let count = |status| steps.iter().filter(|step| step.status == status).count();
    if count(Status::InProgress) > 1 {
        return Err("work on one step at a time: only one can be in progress".to_string());
    }
    let (done, all) = (count(Status::Done), steps.len());
    Ok(format!(
        "The user sees the plan: {done} of {all} steps are done."
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    plan: String,
}

fn question(plan: &str) -> Question {
    let option = |(label, description): &(&str, &str)| QuestionOption {
        label: label.to_string(),
        description: Some(description.to_string()),
    };
    Question {
        text: format!("The agent proposes this plan:\n\n{}", plan.trim()),
        options: CHOICES.iter().map(option).collect(),
        multiple: false,
    }
}

/// The mode that the user chose for the work, and what the model hears.
fn decided(reply: &Reply) -> (Option<Mode>, String) {
    let start = "The user accepted the plan. The session is not in plan mode any more: \
                 start with the work now.";
    match reply {
        Reply::Options(chosen) if chosen == &[0] => (Some(Mode::Ask), start.to_string()),
        Reply::Options(chosen) if chosen == &[1] => (Some(Mode::AcceptEdits), start.to_string()),
        Reply::Text(text) => {
            let said = format!("The user did not accept the plan yet, and said: {text}");
            (None, said)
        }
        _ => {
            let said = "The user wants to go on with the plan. Ask what it should have, or \
                        make it better, and propose it again.";
            (None, said.to_string())
        }
    }
}

pub struct ToolPlan;

#[async_trait]
impl Plugin for ToolPlan {
    fn manifest(&self) -> Manifest {
        Manifest::new("tool-plan")
            .requires::<dyn ToolRegistry>()
            .requires::<dyn Questions>()
            .requires::<dyn AgentService>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let registry = ctx.require::<dyn ToolRegistry>()?;
        let update = ToolDef {
            name: UPDATE_PLAN.to_string(),
            description: "Shows the user the steps of the work and how far it is. Call it \
                          with the whole list each time: when the work has several steps, \
                          when a step begins, and when one is done."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "steps": {
                        "type": "array",
                        "maxItems": MAX_STEPS,
                        "items": {
                            "type": "object",
                            "properties": {
                                "text": {"type": "string", "description": "A few words."},
                                "status": {"type": "string", "enum": ["pending", "in_progress", "done"]},
                            },
                            "required": ["text", "status"],
                            "additionalProperties": false,
                        },
                    },
                },
                "required": ["steps"],
                "additionalProperties": false,
            }),
            effect: Effect::None,
            concurrent: false,
            run: ctx.callback(|(call, _): (ToolCall, ToolCx)| async move {
                match serde_json::from_value::<Steps>(call.arguments) {
                    Ok(steps) => match updated(&steps) {
                        Ok(said) => ToolOutput::ok(said),
                        Err(why) => ToolOutput::error(why),
                    },
                    Err(e) => ToolOutput::error(format!("the arguments are wrong: {e}")),
                }
            }),
        };
        registry.register(&ctx, update)?;

        let questions = ctx.require::<dyn Questions>()?;
        let agent = ctx.require::<dyn AgentService>()?;
        let propose = ToolDef {
            name: PROPOSE_PLAN.to_string(),
            description: "Shows the user a plan and asks whether the work starts. Use it in \
                          plan mode when the plan is complete: what will change, in which \
                          files, and how it is checked."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {"plan": {"type": "string", "description": "The whole plan, in Markdown."}},
                "required": ["plan"],
                "additionalProperties": false,
            }),
            effect: Effect::None,
            concurrent: false,
            run: ctx.callback(move |(call, cx): (ToolCall, ToolCx)| {
                let (questions, agent) = (questions.clone(), agent.clone());
                async move { propose(&*questions, agent, call, cx).await }
            }),
        };
        registry.register(&ctx, propose)?;

        ctx.on::<ContextBuild>(|mut event: ContextBuild| async move {
            // At the end, so that the start of the request stays as it was.
            if event.mode == Mode::Plan {
                event.messages.push(Message::user(IN_PLAN_MODE));
            }
            Ok(Intercept::Continue(event))
        })?;
        Ok(())
    }
}

async fn propose(
    questions: &dyn Questions,
    agent: Arc<dyn AgentService>,
    call: ToolCall,
    cx: ToolCx,
) -> ToolOutput {
    let proposal: Proposal = match serde_json::from_value(call.arguments) {
        Ok(proposal) => proposal,
        Err(e) => return ToolOutput::error(format!("the arguments are wrong: {e}")),
    };
    if proposal.plan.trim().is_empty() {
        return ToolOutput::error("the plan is empty");
    }
    let reply = match questions.ask(&cx, question(&proposal.plan)).await {
        Ok(reply) => reply,
        Err(error) => return ToolOutput::error(error.to_string()),
    };
    let (mode, said) = decided(&reply);
    if let Some(mode) = mode
        && let Err(error) = agent.set_mode(cx.session.clone(), mode).await
    {
        return ToolOutput::error(format!("the mode did not change: {error}"));
    }
    ToolOutput::ok(said)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_of_steps() {
        let steps = |value| serde_json::from_value::<Steps>(value).map_err(|e| e.to_string());
        let list = steps(json!({"steps": [
            {"text": "Read the code", "status": "done"},
            {"text": "Change it", "status": "in_progress"},
            {"text": "Run the tests", "status": "pending"},
        ]}));
        let said = updated(&list.unwrap()).unwrap();
        assert_eq!(said, "The user sees the plan: 1 of 3 steps are done.");
        let two = steps(json!({"steps": [
            {"text": "a", "status": "in_progress"},
            {"text": "b", "status": "in_progress"},
        ]}));
        assert!(
            updated(&two.unwrap())
                .unwrap_err()
                .contains("one step at a time")
        );
        let empty = steps(json!({"steps": [{"text": " ", "status": "pending"}]}));
        assert!(updated(&empty.unwrap()).is_err());
        assert!(steps(json!({"steps": [{"text": "a", "status": "later"}]})).is_err());
        assert!(updated(&steps(json!({"steps": []})).unwrap()).is_ok());
    }

    #[test]
    fn what_the_user_does_with_a_plan() {
        let asked = question("  1. Do it.\n");
        assert!(asked.text.ends_with("1. Do it.") && asked.options.len() == 3);
        assert_eq!(decided(&Reply::Options(vec![0])).0, Some(Mode::Ask));
        assert_eq!(decided(&Reply::Options(vec![1])).0, Some(Mode::AcceptEdits));
        for stays in [Reply::Options(vec![2]), Reply::Skipped] {
            assert_eq!(decided(&stays).0, None);
        }
        let (mode, said) = decided(&Reply::Text("Not the database.".into()));
        assert!(mode.is_none() && said.ends_with("Not the database."));
    }
}
