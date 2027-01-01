use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use contract_session::{SessionId, ToolCallId, TurnId};
use contract_tools::{
    Approval, CallError, RegisterError, ToolAfter, ToolBefore, ToolCall, ToolCx, ToolDef,
    ToolFilter, ToolInfo, ToolOutput, ToolRegistry, available_to,
};
use mh_core::{Context, RejectCause, Rejected, async_trait};

use crate::NAME;
use crate::outputs::Outputs;

pub struct Registry {
    /// Sends the events.
    ctx: Context,
    outputs: Outputs,
    tools: Arc<Mutex<BTreeMap<String, Arc<ToolDef>>>>,
    running: Mutex<Vec<Arc<Running>>>,
}

/// A call in progress. Other calls name it as their parent.
struct Running {
    turn: TurnId,
    id: ToolCallId,
    /// A handler broke during a call below this one. The tool cannot hide that: this
    /// call fails with it, whatever the tool returns.
    broken: OnceLock<Rejected>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Registry {
    pub fn new(ctx: Context, outputs: Outputs) -> Self {
        Self {
            ctx,
            outputs,
            tools: Arc::default(),
            running: Mutex::default(),
        }
    }

    fn find(&self, name: &str, filter: &ToolFilter) -> Result<Arc<ToolDef>, CallError> {
        let tool = lock(&self.tools).get(name).cloned();
        tool.filter(|_| filter.allows(name))
            .ok_or_else(|| CallError::NotAllowed(name.to_string()))
    }

    async fn run(&self, call: ToolCall, cx: &ToolCx) -> Result<ToolOutput, CallError> {
        let find = |name: &str| {
            if !available_to(&cx.agent, name, cx.parent.is_some()) {
                return Err(CallError::NotAllowed(name.to_string()));
            }
            self.find(name, &cx.allowed)
        };
        let tool = find(&call.name)?;
        if call.is_too_deep() {
            return Ok(ToolOutput::error("the arguments are nested too deeply"));
        }
        let id = call.id.clone();
        // As they are now: the user can have changed them since the turn began.
        let (mode, rules) = cx.policy.now();
        let before = ToolBefore {
            session: cx.session.clone(),
            agent: cx.agent.clone(),
            turn: cx.turn.clone(),
            call,
            parent: cx.parent.clone(),
            effect: tool.effect,
            approval: Approval::Undecided,
            mode,
            rules,
        };
        let before = self.ctx.emit(before).await.map_err(CallError::Rejected)?;

        // A handler can have changed the call, also to another tool. Only the name and
        // the arguments of the event count.
        let tool = find(&before.call.name)?;
        if tool.effect.is_some() && !before.is_approved() {
            let reason = match before.approval {
                Approval::Undecided => {
                    "this tool changes something, and nobody can approve that here"
                }
                Approval::Approved { .. } => "the call was changed after it was approved",
            };
            return Err(CallError::Rejected(Rejected {
                by: NAME.to_string(),
                cause: RejectCause::Handler(reason.to_string()),
            }));
        }
        let call = ToolCall { id, ..before.call };
        let output = tool.run.call((call.clone(), cx.clone())).await;
        let output = output.map_err(|_| CallError::Gone(tool.name.clone()))?;

        let after = ToolAfter {
            session: cx.session.clone(),
            agent: cx.agent.clone(),
            turn: cx.turn.clone(),
            call,
            parent: cx.parent.clone(),
            output: output.clone(),
        };
        self.ctx.emit(after).await;
        Ok(self.outputs.cut(output, cx).await)
    }

    fn enter(&self, call: &ToolCall, cx: &ToolCx) -> Entered<'_> {
        let running = Arc::new(Running {
            turn: cx.turn.clone(),
            id: call.id.clone(),
            broken: OnceLock::new(),
        });
        lock(&self.running).push(running.clone());
        Entered {
            registry: self,
            running,
        }
    }
}

/// Takes the call out of `running`, also when its future is dropped.
struct Entered<'a> {
    registry: &'a Registry,
    running: Arc<Running>,
}

impl Drop for Entered<'_> {
    fn drop(&mut self) {
        lock(&self.registry.running).retain(|other| !Arc::ptr_eq(other, &self.running));
    }
}

#[async_trait]
impl ToolRegistry for Registry {
    fn register(&self, ctx: &Context, tool: ToolDef) -> Result<(), RegisterError> {
        let name = tool.name.clone();
        let tool = Arc::new(tool);
        {
            let mut tools = lock(&self.tools);
            if tools.contains_key(&name) {
                return Err(RegisterError::Duplicate(name));
            }
            tools.insert(name.clone(), tool);
        }
        let tools = self.tools.clone();
        let undo = {
            let name = name.clone();
            async move { drop(lock(&tools).remove(&name)) }
        };
        ctx.effect(undo).map_err(|error| {
            lock(&self.tools).remove(&name);
            error.into()
        })
    }

    fn list(&self, filter: &ToolFilter) -> Vec<ToolInfo> {
        let tools = lock(&self.tools);
        let allowed = tools.values().filter(|tool| filter.allows(&tool.name));
        allowed
            .map(|tool| ToolInfo {
                name: tool.name.clone(),
                description: tool.description.clone(),
                parameters: tool.parameters.clone(),
                effect: tool.effect,
                concurrent: tool.concurrent,
            })
            .collect()
    }

    async fn forget(&self, session: &SessionId) {
        self.outputs.forget(session).await;
    }

    async fn call(&self, call: ToolCall, cx: ToolCx) -> Result<ToolOutput, CallError> {
        let entered = self.enter(&call, &cx);
        let mut result = self.run(call, &cx).await;
        if let Some(broken) = entered.running.broken.get() {
            result = Err(CallError::Rejected(broken.clone()));
        }
        if let Err(error @ CallError::Rejected(rejected)) = &result
            && !error.is_for_the_model()
            && let Some(parent) = &cx.parent
        {
            for other in lock(&self.running).iter() {
                if other.turn == cx.turn && other.id == *parent {
                    let _ = other.broken.set(rejected.clone());
                }
            }
        }
        result
    }
}
