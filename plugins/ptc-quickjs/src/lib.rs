//! `run_script`: the model writes a script that calls several tools, and gets only the
//! result.
//!
//! The specification is `plans/plugins.md`, "Programmatic tool calling". Every run has a
//! new engine on its own thread. The calls of the script go through the registry like the
//! calls of the model, so a script can do nothing without the usual approvals.

use std::fmt::Write as _;
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use contract_session::ToolCallId;
use contract_tools::{Effect, ToolCall, ToolCx, ToolDef, ToolOutput, ToolRegistry};
use futures_util::FutureExt as _;
use futures_util::future::{BoxFuture, join_all};
use js_engine::{Engine, Host, InvokeError, InvokeOpts, Modules, OnCall, Program};
use mh_core::{Context, Manifest, Plugin, async_trait};
use serde::Deserialize;
use serde_json::{Value, json};

const NAME: &str = "run_script";
const DESCRIPTION: &str = "Runs a JavaScript program that can call your other tools, and gives \
back only what it returns. Use it for several calls that depend on each other, or to pick a \
small part out of large results.\n\
The code is the body of an async function: use `await`, and `return` the result.\n\
`await tools.<name>(args)` calls a tool with the same arguments as usual and gives its output \
as a string. It throws an error when the call fails or is rejected.\n\
`console.log` adds to the result. There are no files, no network, no timers and no modules.";

/// The most text from `console.log` that is kept. Everything else is cut like the output
/// of any tool.
const MAX_LOG: usize = 1 << 20;
/// How many threads of stopped scripts can still be busy.
const MAX_BUSY: usize = 4;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub engine: js_engine::Limits,
    /// For the whole script, without the time of its tool calls.
    pub total: Duration,
    pub calls: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            engine: js_engine::Limits::default(),
            total: Duration::from_secs(120),
            calls: 50,
        }
    }
}

#[derive(Default)]
pub struct PtcQuickjs {
    limits: Limits,
}

impl PtcQuickjs {
    /// For tests.
    pub fn with_limits(limits: Limits) -> Self {
        Self { limits }
    }
}

#[async_trait]
impl Plugin for PtcQuickjs {
    fn manifest(&self) -> Manifest {
        Manifest::new("ptc-quickjs").requires::<dyn ToolRegistry>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let tools = ctx.require::<dyn ToolRegistry>()?;
        let scripts = Arc::new(Scripts {
            tools: tools.clone(),
            limits: self.limits,
            busy: Mutex::default(),
        });
        let run = {
            let scripts = scripts.clone();
            ctx.callback(move |(call, cx)| {
                let scripts = scripts.clone();
                async move { scripts.run(call, cx).await }
            })
        };
        // The scripts that ran were cancelled before this.
        ctx.effect(async move {
            let engines = std::mem::take(&mut *scripts.busy());
            join_all(engines.iter().map(Engine::close)).await;
        })?;
        let tool = ToolDef {
            name: NAME.to_string(),
            description: DESCRIPTION.to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "code": { "type": "string", "description": "The body of an async function." }
                },
                "required": ["code"],
                "additionalProperties": false
            }),
            // What a script changes, it changes with the calls of other tools.
            effect: Effect::None,
            concurrent: false,
            run,
        };
        tools.register(&ctx, tool)?;
        Ok(())
    }
}

struct Scripts {
    tools: Arc<dyn ToolRegistry>,
    limits: Limits,
    /// Stopped scripts whose thread had not ended when the last look was taken.
    busy: Mutex<Vec<Engine>>,
}

/// A script that runs. Its thread is told to stop when this is dropped.
struct Script<'a> {
    engine: Engine,
    scripts: &'a Scripts,
}

impl Drop for Script<'_> {
    fn drop(&mut self) {
        self.engine.stop();
        if !self.engine.has_ended() {
            self.scripts.busy().push(self.engine.clone());
        }
    }
}

/// A script has nothing but its tools.
struct NoHost;

impl Host for NoHost {
    fn now(&self, name: &str, _: Value) -> Result<Value, String> {
        Err(format!("there is no `{name}`"))
    }

    fn later(&self, name: String, _: Value) -> BoxFuture<'static, Result<Value, String>> {
        async move { Err(format!("there is no `{name}`")) }.boxed()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    code: String,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Scripts {
    fn busy(&self) -> MutexGuard<'_, Vec<Engine>> {
        lock(&self.busy)
    }

    async fn run(&self, call: ToolCall, cx: ToolCx) -> ToolOutput {
        let args: Args = match serde_json::from_value(call.arguments) {
            Ok(args) => args,
            Err(error) => return ToolOutput::error(format!("wrong arguments: {error}")),
        };
        let busy = {
            let mut busy = self.busy();
            busy.retain(|engine| !engine.has_ended());
            busy.len()
        };
        if busy >= MAX_BUSY {
            return ToolOutput::error(format!(
                "{busy} earlier scripts were stopped and still use the processor, so no new one \
                 can start. Try again later, or do without a script"
            ));
        }
        let log = Arc::new(Mutex::new(Log::default()));
        let program = Program {
            glue: include_str!("glue.js"),
            modules: Arc::new(Modules::new()),
            log: {
                let log = log.clone();
                Box::new(move |_, text| lock(&log).add(&text))
            },
        };
        let started = Engine::start("script", program, self.limits.engine, Arc::new(NoHost));
        let (engine, driver) = match started {
            Ok(started) => started,
            Err(error) => return ToolOutput::error(format!("cannot start a thread: {error}")),
        };
        let script = Script {
            engine,
            scripts: self,
        };

        let names = self.tools.list(&cx.allowed).into_iter().map(|t| t.name);
        let names: Vec<_> = names
            .filter(|name| name != NAME && !contract_tools::is_plugin_tool(name))
            .collect();
        let called = Arc::new(Mutex::new(Vec::new()));
        let opts = InvokeOpts {
            limit: Some(self.limits.total),
            on_call: Some(self.on_call(call.id, cx, called.clone())),
        };
        let args = json!({ "code": args.code, "names": names });
        let mut result = pin!(script.engine.invoke("run", args, opts));
        let result = tokio::select! {
            biased;
            result = &mut result => result,
            // It has stopped, and the invocation knows why.
            () = driver => result.await,
        };
        // An ordinary thread ends at once, and is not counted as a busy one.
        script.engine.close().await;
        self.output(result, &lock(&log), &lock(&called))
    }

    /// What `tools.<name>(args)` does. `called` gets the names.
    fn on_call(&self, parent: ToolCallId, cx: ToolCx, called: Arc<Mutex<Vec<String>>>) -> OnCall {
        let (tools, limit) = (self.tools.clone(), self.limits.calls);
        Arc::new(move |name, arguments| {
            let number = {
                let mut called = lock(&called);
                if called.len() >= limit {
                    let error = format!("a script can call tools {limit} times at most");
                    return async { Err(error) }.boxed();
                }
                called.push(name.clone());
                called.len()
            };
            let call = ToolCall {
                id: ToolCallId(format!("{parent}/{number}")),
                name,
                arguments,
            };
            let cx = ToolCx {
                // When a handler breaks, the registry lets `run_script` fail too, also
                // when the script catches the error.
                parent: Some(parent.clone()),
                ..cx.clone()
            };
            let tools = tools.clone();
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

    fn output(
        &self,
        result: Result<Value, InvokeError>,
        log: &Log,
        called: &[String],
    ) -> ToolOutput {
        let (mut text, is_error) = match result {
            Ok(Value::String(value)) => (value, false),
            Ok(_) => ("(the script returned nothing)".to_string(), false),
            Err(InvokeError::Thrown(thrown)) => {
                let text = format!("the script failed: {}\n{}", thrown.message, thrown.stack);
                (text.trim_end().to_string(), true)
            }
            Err(InvokeError::Timeout(limit)) => {
                let text = format!(
                    "the script was stopped: it took longer than {limit:?}, without the time of \
                     its tool calls"
                );
                (text, true)
            }
            Err(InvokeError::Stopped(reason)) => {
                (format!("the script was stopped: {reason}"), true)
            }
        };
        if !log.text.is_empty() {
            let _ = write!(text, "\n\nconsole.log:\n{}", log.text.trim_end());
            if log.is_cut {
                text.push_str("\n(the rest was dropped)");
            }
        }
        if !called.is_empty() {
            let _ = write!(text, "\n\ntools called: {}", summary(called));
        }
        match is_error {
            true => ToolOutput::error(text),
            false => ToolOutput::ok(text),
        }
    }
}

/// Like `list_dir, read_file (3 times)`.
fn summary(called: &[String]) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for name in called {
        match counts.iter_mut().find(|(other, _)| other == name) {
            Some((_, count)) => *count += 1,
            None => counts.push((name, 1)),
        }
    }
    let each = counts.iter().map(|(name, count)| match count {
        1 => name.to_string(),
        count => format!("{name} ({count} times)"),
    });
    each.collect::<Vec<_>>().join(", ")
}

/// The text of `console.log`.
#[derive(Default)]
struct Log {
    text: String,
    is_cut: bool,
}

impl Log {
    fn add(&mut self, line: &str) {
        self.is_cut |= self.text.len() + line.len() > MAX_LOG;
        if !self.is_cut {
            self.text.push_str(line);
            self.text.push('\n');
        }
    }
}
