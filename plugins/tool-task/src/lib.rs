//! `task`: the model gives a piece of work to another agent. That agent works in a
//! session of its own, below the session of the model, and its last reply is the
//! result. The model does not see what the other agent read on the way, so its own
//! context stays small.
//!
//! Also the agent `explore`, which can only look.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, PoisonError};

use contract_agent::{
    AgentDef, AgentId, AgentRegistry, AgentService, ContextBuild, Message, ParentTurn, Prompted,
    RequestKey, SessionEvent, SessionId, SessionItem, SessionOpts, ToolFilter, TurnOutcome,
    UserInput, WhenBusy,
};
use contract_llm::Block;
use contract_tools::{Effect, ToolCall, ToolCx, ToolDef, ToolOutput, ToolRegistry};
use futures_util::StreamExt as _;
use mh_core::{Context, Intercept, Manifest, Plugin, async_trait};
use serde::Deserialize;
use serde_json::json;

pub const TASK: &str = "task";
/// The agent that only looks.
pub const EXPLORE: &str = "explore";
/// The tools of `explore`: the ones of mh that change nothing.
const LOOKS: [&str; 5] = ["read_file", "list_dir", "grep", "glob", "read_output"];

const EXPLORE_PROMPT: &str = "You find things out in the files of a project, for another \
    agent that gave you this task. You can read and search, and you cannot change \
    anything. Work until you can answer the task. Your last message is all that the other \
    agent gets: put the whole answer there, with the paths and the lines that matter.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    agent: String,
    task: String,
}

/// The sessions that this plugin made. A task gives no tasks: one level is enough to
/// keep the context small, and more levels are hard to follow.
type Made = Arc<Mutex<HashSet<SessionId>>>;

pub struct ToolTask;

#[async_trait]
impl Plugin for ToolTask {
    fn manifest(&self) -> Manifest {
        Manifest::new("tool-task")
            .requires::<dyn ToolRegistry>()
            .requires::<dyn AgentRegistry>()
            .requires::<dyn AgentService>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let agents = ctx.require::<dyn AgentRegistry>()?;
        let explore = AgentDef {
            id: AgentId::new(EXPLORE),
            description: "Finds something out in the files, and changes nothing.".to_string(),
            system_prompt: EXPLORE_PROMPT.to_string(),
            model: None,
            tools: ToolFilter::Only(LOOKS.map(String::from).to_vec()),
        };
        agents.register(&ctx, explore)?;

        let agent = ctx.require::<dyn AgentService>()?;
        let made = Made::default();
        let tool = ToolDef {
            name: TASK.to_string(),
            description: "Gives a task to another agent and returns its last message. The \
                 other agent starts with nothing but the task: say all that it needs to \
                 know. The ids of the agents that you can give a task to, and what each \
                 is for, are at the end of the request. Several tasks in one reply run \
                 at the same time."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "agent": {"type": "string", "description": "The id of the agent, like `explore`."},
                    "task": {"type": "string", "description": "What to do, and what the answer should have."},
                },
                "required": ["agent", "task"],
                "additionalProperties": false,
            }),
            effect: Effect::None,
            concurrent: true,
            run: ctx.callback(move |(call, cx): (ToolCall, ToolCx)| {
                let (agent, made) = (agent.clone(), made.clone());
                async move {
                    match run(&*agent, &made, call, cx).await {
                        Ok(answer) => ToolOutput::ok(answer),
                        Err(why) => ToolOutput::error(why),
                    }
                }
            }),
        };
        ctx.require::<dyn ToolRegistry>()?.register(&ctx, tool)?;

        // At the end, so that the start of the request stays as it was, and only for an
        // agent that can give tasks.
        ctx.on::<ContextBuild>({
            let agents = agents.clone();
            move |mut event: ContextBuild| {
                let agents = agents.clone();
                async move {
                    let can = agents
                        .resolve(&event.agent, &event.cwd)
                        .is_some_and(|def| def.tools.allows(TASK));
                    if can {
                        let roles = agents.list_at(&event.cwd);
                        if !roles.is_empty() {
                            let mut text = String::from(
                                "The agents that you can give a task to with `task`, by id:",
                            );
                            for role in roles {
                                let _ = write!(text, "\n- {}: {}", role.id, role.description);
                            }
                            event.messages.push(Message::user(text));
                        }
                    }
                    Ok(Intercept::Continue(event))
                }
            }
        })?;
        Ok(())
    }
}

fn new_key() -> RequestKey {
    RequestKey(uuid::Uuid::new_v4().to_string())
}

/// Runs the task in a new session below the one of the call. Returns the last text of
/// the other agent, or why there is none.
async fn run(
    agent: &dyn AgentService,
    made: &Made,
    call: ToolCall,
    cx: ToolCx,
) -> Result<String, String> {
    let args: Args = serde_json::from_value(call.arguments)
        .map_err(|e| format!("the arguments are wrong: {e}"))?;
    if args.task.trim().is_empty() {
        return Err("the task is empty".to_string());
    }
    let sessions = || made.lock().unwrap_or_else(PoisonError::into_inner);
    if sessions().contains(&cx.session) {
        return Err("a task cannot give tasks to other agents: do the work yourself".to_string());
    }
    let (mode, _) = cx.policy.now();
    let opts = SessionOpts {
        parent: Some(ParentTurn {
            session: cx.session.clone(),
            turn: cx.turn.clone(),
        }),
        cwd: Some(cx.cwd.clone()),
        mode,
        ..SessionOpts::new(AgentId::new(args.agent))
    };
    let made_now = agent.create_session(opts, new_key()).await;
    let session = made_now.map_err(|error| format!("the task did not start: {error}"))?;
    sessions().insert(session.clone());
    let done = work(agent, &session, args.task).await;
    sessions().remove(&session);
    done
}

async fn work(
    agent: &dyn AgentService,
    session: &SessionId,
    task: String,
) -> Result<String, String> {
    let failed = |error: contract_agent::AgentError| format!("the task did not start: {error}");
    // First the events, so that none of the turn is missed.
    let mut events = agent
        .subscribe(session.clone(), None)
        .await
        .map_err(failed)?;
    let prompted = agent.prompt(
        session.clone(),
        UserInput::new(task),
        new_key(),
        WhenBusy::Reject,
    );
    let turn = match prompted.await.map_err(failed)? {
        Prompted::Turn(turn) => turn,
        Prompted::Queued(_) => return Err("the task did not start".to_string()),
    };
    let mut answer = String::new();
    while let Some(item) = events.next().await {
        let SessionItem::Durable { event, .. } = item else {
            continue;
        };
        match event {
            SessionEvent::AssistantMessage { content, .. } => {
                let texts = content.iter().filter_map(|block| match block {
                    Block::Text { text, .. } => Some(text.as_str()),
                    _ => None,
                });
                let text = texts.collect::<Vec<_>>().join("\n");
                if !text.trim().is_empty() {
                    answer = text;
                }
            }
            SessionEvent::TurnEnded {
                turn: ended,
                outcome,
                ..
            } if ended == turn => {
                return match outcome {
                    TurnOutcome::Completed if answer.trim().is_empty() => {
                        Ok("[The other agent ended without a message.]".to_string())
                    }
                    TurnOutcome::Completed => Ok(answer),
                    TurnOutcome::Cancelled { reason } => {
                        Err(format!("the task was stopped: {reason}"))
                    }
                    TurnOutcome::Failed { reason } => Err(format!("the task failed: {reason}")),
                };
            }
            _ => {}
        }
    }
    Err("the events of the task stopped before it ended".to_string())
}
