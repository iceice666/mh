//! What a plugin can ask for, and how the rest of mh calls its functions. The other side
//! is `glue.js`.
//!
//! All of this stays on the threads of the host. The thread of the plugin owns none of it,
//! so it does not matter when that thread ends.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use contract_agent::{AGENT_REGISTRY, AgentDef, ContextBuild};
use contract_llm::{Message, ModelId};
use contract_session::{AgentId, ToolCallId};
use contract_tools::{
    Effect, TOOL_REGISTRY, ToolAfter, ToolBefore, ToolCall, ToolCx, ToolDef, ToolFilter, ToolOutput,
};
use contract_ui::{
    Action, ActionResult, Command, Component, ContributionId, DataContribution, Panel, StatusItem,
    UI_REGISTRY,
};
use futures_util::FutureExt as _;
use futures_util::future::BoxFuture;
use js_engine::{Engine, Host, InvokeError, InvokeOpts, OnCall};
use mh_core::{Context, Event, HandlerOpts, Intercept};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Shared;

/// The Services that a plugin can name in `requires`.
pub const SERVICES: [&str; 3] = [TOOL_REGISTRY, AGENT_REGISTRY, UI_REGISTRY];
/// The longest time for one `undo` of a plugin.
const UNDO_LIMIT: Duration = Duration::from_secs(1);

pub struct Bridge {
    shared: Arc<Shared>,
    /// Set right after the engine was made.
    pub engine: OnceLock<Engine>,
    /// Set before `apply`.
    pub scope: OnceLock<Scope>,
}

/// The scope of the plugin, and what it can use.
pub struct Scope {
    pub ctx: Context,
    pub requires: BTreeSet<String>,
}

/// A function of the plugin.
#[derive(Clone)]
struct Function {
    engine: Engine,
    name: String,
}

impl Function {
    async fn call(&self, args: Value, opts: InvokeOpts) -> Result<Value, InvokeError> {
        self.engine.invoke(&self.name, args, opts).await
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Tool {
    name: String,
    description: String,
    parameters: Value,
    side_effect: SideEffect,
    run: String,
}

/// `sideEffect` of a tool: `true`, `false` or `"files"`.
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(untagged)]
enum SideEffect {
    Any(bool),
    Named(Named),
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Named {
    Files,
}

impl From<SideEffect> for Effect {
    fn from(effect: SideEffect) -> Self {
        match effect {
            SideEffect::Any(false) => Self::None,
            SideEffect::Any(true) => Self::Any,
            SideEffect::Named(Named::Files) => Self::Files,
        }
    }
}

impl From<Effect> for SideEffect {
    fn from(effect: Effect) -> Self {
        match effect {
            Effect::None => Self::Any(false),
            Effect::Any => Self::Any(true),
            Effect::Files => Self::Named(Named::Files),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Agent {
    id: String,
    description: String,
    system_prompt: String,
    model: Option<ModelId>,
    tools: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind", content = "item")]
enum UiDeclaration {
    #[serde(rename_all = "camelCase")]
    Command {
        name: Option<String>,
        title: String,
        shortcut: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    StatusItem {
        text: String,
    },
    Panel(Panel),
}

impl UiDeclaration {
    fn into_contribution(self, has_run: bool) -> Result<DataContribution, String> {
        // Commands and status items have just one action each.
        let action = Action::new("run");
        Ok(match self {
            Self::Command {
                name,
                title,
                shortcut,
            } => DataContribution::Command(Command {
                name,
                title,
                shortcut,
                action,
            }),
            Self::StatusItem { text } => DataContribution::StatusItem(StatusItem {
                text,
                action: has_run.then_some(action),
            }),
            Self::Panel(panel) => {
                panel.validate()?;
                if !has_run
                    && panel
                        .children
                        .iter()
                        .any(|child| matches!(child, Component::Button { .. }))
                {
                    return Err("a panel with buttons needs a `run` function".into());
                }
                DataContribution::Panel(panel)
            }
        })
    }
}

#[derive(Deserialize)]
struct On {
    event: String,
    priority: i32,
    run: String,
}

/// The answer of an interception handler.
#[derive(Deserialize)]
struct Answer<T> {
    reject: Option<String>,
    #[serde(default)]
    approve: bool,
    changes: Option<T>,
}

#[derive(Deserialize)]
struct ChangedCall {
    name: String,
    #[serde(default)]
    args: Value,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ChangedMessage {
    /// The message with this number, as it was.
    Same(usize),
    New(Message),
}

/// The text of `serde` names the field that is wrong.
fn read<T: DeserializeOwned>(args: Value) -> Result<T, String> {
    serde_json::from_value(args).map_err(|error| error.to_string())
}

fn text(error: impl std::error::Error) -> String {
    error.to_string()
}

impl Bridge {
    pub fn new(shared: Arc<Shared>) -> Self {
        Self {
            shared,
            engine: OnceLock::new(),
            scope: OnceLock::new(),
        }
    }

    fn ctx(&self) -> Result<&Context, String> {
        let scope = self.scope.get().ok_or("the plugin was not started yet")?;
        Ok(&scope.ctx)
    }

    fn ctx_for(&self, service: &str) -> Result<&Context, String> {
        let ctx = self.ctx()?;
        let requires = self.scope.get().map(|scope| &scope.requires);
        match requires.is_some_and(|requires| requires.contains(service)) {
            true => Ok(ctx),
            false => Err(format!("`{service}` is not in `requires` of the manifest")),
        }
    }

    fn function(&self, name: String) -> Result<Function, String> {
        let engine = self.engine.get().ok_or("the plugin was not started yet")?;
        Ok(Function {
            engine: engine.clone(),
            name,
        })
    }

    fn register_tool(&self, tool: Tool) -> Result<(), String> {
        let ctx = self.ctx_for(TOOL_REGISTRY)?;
        let function = self.function(tool.run)?;
        let shared = self.shared.clone();
        let run = ctx.callback(move |(call, cx): (ToolCall, ToolCx)| {
            run_tool(shared.clone(), function.clone(), call, cx)
        });
        let tool = ToolDef {
            name: tool.name,
            description: tool.description,
            parameters: tool.parameters,
            effect: tool.side_effect.into(),
            concurrent: false,
            run,
        };
        self.shared.tools.register(ctx, tool).map_err(text)
    }

    fn register_agent(&self, agent: Agent) -> Result<(), String> {
        let ctx = self.ctx_for(AGENT_REGISTRY)?;
        let agent = AgentDef {
            id: AgentId(agent.id),
            description: agent.description,
            system_prompt: agent.system_prompt,
            model: agent.model,
            tools: agent.tools.map_or(ToolFilter::All, ToolFilter::Only),
        };
        self.shared.agents.register(ctx, agent).map_err(text)
    }

    fn add_item(&self, run: Option<String>, item: UiDeclaration) -> Result<ContributionId, String> {
        let ctx = self.ctx_for(UI_REGISTRY)?;
        let item = item.into_contribution(run.is_some())?;
        let function = run.map(|run| self.function(run)).transpose()?;
        let limit = self.shared.await_limit;
        let on_action = ctx.callback(move |action: Action| {
            let function = function.clone();
            async move {
                let function = function.ok_or("this item does nothing")?;
                run_action(function, action, limit).await
            }
        });
        self.shared.ui.add(ctx, item, on_action).map_err(text)
    }

    fn on(&self, on: On) -> Result<(), String> {
        let ctx = self.ctx()?;
        let function = self.function(on.run)?;
        let mut opts = HandlerOpts {
            priority: on.priority,
            timeout: Some(self.shared.await_limit),
        };
        let added = match on.event.as_str() {
            ToolBefore::NAME => {
                let by = ctx.path().to_string();
                ctx.on_with::<ToolBefore>(opts, move |event: ToolBefore| {
                    tool_before(function.clone(), event, by.clone())
                })
            }
            ContextBuild::NAME => ctx.on_with::<ContextBuild>(opts, move |event: ContextBuild| {
                context_build(function.clone(), event)
            }),
            ToolAfter::NAME => {
                // The limit of the core for notifications.
                opts.timeout = None;
                ctx.on_with::<ToolAfter>(opts, move |event: Arc<ToolAfter>| {
                    tool_after(function.clone(), event)
                })
            }
            other => return Err(format!("there is no event `{other}` for plugins")),
        };
        added.map_err(text)
    }

    fn effect(&self, run: String) -> Result<(), String> {
        let ctx = self.ctx()?;
        let function = self.function(run)?;
        let scope = ctx.path().to_string();
        let undo = async move {
            let opts = InvokeOpts {
                limit: Some(UNDO_LIMIT),
                on_call: None,
            };
            match function.call(Value::Null, opts).await {
                Ok(_) | Err(InvokeError::Stopped(_)) => {}
                Err(error) => tracing::warn!(%scope, %error, "an effect of a JS plugin failed"),
            }
        };
        ctx.effect(undo).map_err(text)
    }
}

impl Host for Bridge {
    fn now(&self, name: &str, mut args: Value) -> Result<Value, String> {
        match name {
            "tools.register" => self.register_tool(read(args)?)?,
            "agents.register" => self.register_agent(read(args)?)?,
            "on" => self.on(read(args)?)?,
            "effect" => self.effect(read(args["run"].take())?)?,
            "ui.add" => {
                let run = read(args["run"].take())?;
                return Ok(json!(self.add_item(run, read(args)?)?));
            }
            "ui.update" => {
                self.ctx_for(UI_REGISTRY)?;
                let id: ContributionId = read(args["id"].take())?;
                let has_run = args["hasRun"] == true;
                let item = read::<UiDeclaration>(args)?.into_contribution(has_run)?;
                self.shared.ui.update(&id, item).map_err(text)?;
            }
            "ui.remove" => {
                self.ctx_for(UI_REGISTRY)?;
                self.shared.ui.remove(&read(args["id"].take())?);
            }
            other => return Err(format!("js-host does not know `{other}`")),
        }
        Ok(Value::Null)
    }

    fn later(&self, name: String, args: Value) -> BoxFuture<'static, Result<Value, String>> {
        let (http, limit) = (self.shared.http.clone(), self.shared.await_limit);
        async move {
            match name.as_str() {
                "fetch" => crate::fetch::fetch(http, read(args)?, limit).await,
                other => Err(format!("js-host does not know `{other}`")),
            }
        }
        .boxed()
    }
}

async fn run_tool(
    shared: Arc<Shared>,
    function: Function,
    call: ToolCall,
    cx: ToolCx,
) -> ToolOutput {
    let args = json!({
        "args": call.arguments,
        "cx": { "session": cx.session, "agent": cx.agent, "cwd": cx.cwd },
    });
    let opts = InvokeOpts {
        limit: Some(shared.await_limit),
        on_call: Some(nested(shared, call.id, cx)),
    };
    match function.call(args, opts).await {
        Ok(Value::String(text)) => ToolOutput::ok(text),
        Ok(other) => ToolOutput::ok(other.to_string()),
        Err(error) => ToolOutput::error(error.to_string()),
    }
}

/// `cx.call`: calls another tool, as a part of the call `parent`.
fn nested(shared: Arc<Shared>, parent: ToolCallId, cx: ToolCx) -> OnCall {
    let last = AtomicU64::new(0);
    Arc::new(move |name, arguments| {
        let number = last.fetch_add(1, Ordering::Relaxed) + 1;
        let call = ToolCall {
            id: ToolCallId(format!("{parent}/{number}")),
            name,
            arguments,
        };
        let cx = ToolCx {
            parent: Some(parent.clone()),
            ..cx.clone()
        };
        let tools = shared.tools.clone();
        async move {
            match tools.call(call, cx).await {
                Ok(output) if !output.is_error => Ok(output.content.into()),
                Ok(output) => Err(output.content),
                Err(error) => Err(error.to_string()),
            }
        }
        .boxed()
    })
}

async fn run_action(function: Function, action: Action, limit: Duration) -> ActionResult {
    let opts = InvokeOpts {
        limit: Some(limit),
        on_call: None,
    };
    let args = json!(action);
    match function.call(args, opts).await {
        Ok(Value::String(text)) => Ok(Some(text)),
        Ok(_) => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

/// The fields that both tool events have. JavaScript calls the arguments `args`, like the
/// parameter of `run`.
macro_rules! tool_event {
    ($event:expr, { $($name:literal: $value:expr),* $(,)? }) => {
        json!({
            "session": $event.session,
            "agent": $event.agent,
            "turn": $event.turn,
            "parent": $event.parent,
            "call": {
                "id": $event.call.id,
                "name": $event.call.name,
                "args": $event.call.arguments,
            },
            $($name: $value),*
        })
    };
}

async fn tool_before(
    function: Function,
    mut event: ToolBefore,
    by: String,
) -> anyhow::Result<Intercept<ToolBefore>> {
    let args = tool_event!(event, {
        "sideEffect": SideEffect::from(event.effect),
        "approved": event.is_approved(),
        "mode": event.mode,
        "rules": event.rules,
    });
    let answer = function.call(args, InvokeOpts::default()).await?;
    let answer: Answer<ChangedCall> = serde_json::from_value(answer)?;
    if let Some(reason) = answer.reject {
        return Ok(Intercept::Reject(reason));
    }
    if let Some(call) = answer.changes {
        event.call.name = call.name;
        event.call.arguments = call.args;
    }
    if answer.approve {
        event.approve(by);
    }
    Ok(Intercept::Continue(event))
}

async fn context_build(
    function: Function,
    mut event: ContextBuild,
) -> anyhow::Result<Intercept<ContextBuild>> {
    let args = serde_json::to_value(&event)?;
    let answer = function.call(args, InvokeOpts::default()).await?;
    let answer: Answer<Vec<ChangedMessage>> = serde_json::from_value(answer)?;
    if let Some(reason) = answer.reject {
        return Ok(Intercept::Reject(reason));
    }
    anyhow::ensure!(!answer.approve, "only a tool call can be approved");
    if let Some(changed) = answer.changes {
        let old = std::mem::take(&mut event.messages);
        let messages = changed.into_iter().map(|message| match message {
            ChangedMessage::New(message) => Some(message),
            ChangedMessage::Same(number) => old.get(number).cloned(),
        });
        event.messages = messages.flatten().collect();
    }
    Ok(Intercept::Continue(event))
}

async fn tool_after(function: Function, event: Arc<ToolAfter>) -> anyhow::Result<()> {
    let output = json!({
        "content": event.output.content,
        "isError": event.output.is_error,
    });
    let args = tool_event!(event, { "output": output });
    function.call(args, InvokeOpts::default()).await?;
    Ok(())
}
