//! The thread of a program. It takes one message at a time, enters JavaScript, runs all
//! jobs, and waits for the next message.

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use rquickjs::context::EvalOptions;
use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::module::Declared;
use rquickjs::{
    CatchResultExt as _, Context, Ctx, Error, Function, Module, Object, Persistent, Runtime,
};
use serde_json::Value;

use crate::memory::Counting;
use crate::state::Shared;
use crate::{
    FromJs, Invocations, Level, Log, Modules, Nested, Program, StopReason, Thrown, candidates,
};

/// The limit of the engine for its own stack.
const JS_STACK: usize = 1 << 20;
/// The stack of the thread. It has to be larger than [`JS_STACK`]: otherwise a deep
/// recursion ends the whole process instead of throwing an error.
pub const THREAD_STACK: usize = 8 << 20;
/// A timer cannot be set further than this.
const MAX_DELAY: f64 = 1e9;

const BRIDGE: &str = include_str!("bridge.js");
/// The name of the glue, which imports the modules of the program.
const GLUE: &str = "mh:glue";

pub type Reply = tokio::sync::oneshot::Sender<Result<String, Thrown>>;

pub enum ToJs {
    Invoke {
        id: u64,
        function: String,
        args: String,
        reply: Reply,
    },
    /// The answer to a promise: JSON of the value or of the message.
    Answer {
        id: u64,
        result: Result<String, String>,
    },
    /// Nobody waits for this call any more.
    Cancel(u64),
    /// Looks at the flags again.
    Wake,
}

/// The part of the bridge that is not in JavaScript.
struct Local {
    replies: HashMap<u64, Reply>,
    timers: BinaryHeap<Reverse<(Instant, u64)>>,
}

struct Entry {
    invoke: Persistent<Function<'static>>,
    answer: Persistent<Function<'static>>,
    fire: Persistent<Function<'static>>,
    cancel: Persistent<Function<'static>>,
}

/// Finds the modules in memory. The thread never reads a file.
struct InMemory(Arc<Modules>);

impl Resolver for InMemory {
    fn resolve<'js>(
        &mut self,
        _: &Ctx<'js>,
        base: &str,
        name: &str,
        _: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        let found = match name.starts_with('.') {
            true => candidates(base, name)
                .into_iter()
                .flatten()
                .find(|name| self.0.contains_key(name)),
            false => self.0.contains_key(name).then(|| name.to_string()),
        };
        found.ok_or_else(|| Error::new_resolving(base, name))
    }
}

impl Loader for InMemory {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js, Declared>> {
        let source = self.0.get(name).ok_or_else(|| Error::new_loading(name))?;
        Module::declare(ctx.clone(), name, source.as_str())
    }
}

/// What the program uses to talk to the host.
#[derive(Clone)]
pub struct Host {
    pub out: tokio::sync::mpsc::UnboundedSender<FromJs>,
    pub to_js: mpsc::Sender<ToJs>,
    pub invocations: Invocations,
    pub shared: Arc<Shared>,
}

impl Host {
    /// One message from JavaScript. Only `now` returns something.
    fn take(
        &self,
        log: &Log,
        local: &RefCell<Local>,
        kind: &str,
        id: u64,
        name: String,
        json: String,
    ) -> String {
        // An interrupt inside a promise is an ordinary rejection, so JavaScript can run
        // for a moment after the end.
        if self.shared.must_interrupt() {
            return stopped();
        }
        match kind {
            "now" => {
                let (reply, answer) = mpsc::channel();
                let _ = self.out.send(FromJs::Now {
                    name,
                    args: json,
                    reply,
                });
                return answer.recv().unwrap_or_else(|_| stopped());
            }
            "later" => drop(self.out.send(FromJs::Later {
                id,
                name,
                args: json,
            })),
            "call" => self.nested(id, name, &json),
            "log" => {
                let level = Level::parse(&name);
                let text: String = serde_json::from_str(&json).unwrap_or_default();
                log(level, text);
            }
            "timer" => {
                let delay: f64 = json.parse().unwrap_or(0.0);
                let delay = Duration::from_secs_f64(delay.clamp(0.0, MAX_DELAY) / 1000.0);
                let at = Reverse((Instant::now() + delay, id));
                local.borrow_mut().timers.push(at);
            }
            "done" => {
                let reply = local.borrow_mut().replies.remove(&id);
                if let Some(reply) = reply {
                    let _ = reply.send(match name.as_str() {
                        "ok" => Ok(json),
                        _ => Err(Thrown::from_json(&json)),
                    });
                }
            }
            _ => {}
        }
        String::new()
    }

    /// `cx.call`, which belongs to an invocation.
    fn nested(&self, id: u64, name: String, json: &str) {
        let (call, args): (u64, Value) = match serde_json::from_str(json) {
            Ok(call) => call,
            Err(error) => {
                let error = Value::String(format!("the arguments cannot be used: {error}"));
                let result = Err(error.to_string());
                return drop(self.to_js.send(ToJs::Answer { id, result }));
            }
        };
        let nested = Nested { id, name, args };
        let sent = match crate::lock(&self.invocations).get(&call) {
            Some(calls) => calls.send(nested).is_ok(),
            None => false,
        };
        if !sent {
            let result = Err("\"the call has ended\"".to_string());
            let _ = self.to_js.send(ToJs::Answer { id, result });
        }
    }
}

/// The answer to a program that was stopped. It never gets to read it.
fn stopped() -> String {
    r#"{"error":"the program was stopped"}"#.to_string()
}

/// Tells the host about the end, also after a panic.
struct End(Arc<Shared>);

impl Drop for End {
    fn drop(&mut self) {
        // It counts only when there is no other reason yet.
        self.0
            .stop(StopReason::Broken("its thread has ended".to_string()));
        self.0.end();
    }
}

pub fn run(program: Program, memory: usize, host: Host, messages: mpsc::Receiver<ToJs>) {
    let shared = host.shared.clone();
    // The host takes the end of this channel for an ordinary end, so it stays open until
    // the reason is known.
    let _out = host.out.clone();
    // Dropped after the engine.
    let _end = End(shared.clone());
    if let Err(error) = serve(program, memory, host, messages) {
        shared.stop(StopReason::Broken(error));
    }
}

fn serve(
    program: Program,
    memory: usize,
    host: Host,
    messages: mpsc::Receiver<ToJs>,
) -> Result<(), String> {
    let shared = host.shared.clone();
    let text = |error: Error| error.to_string();
    let runtime = Runtime::new_with_alloc(Counting::new(memory, shared.clone())).map_err(text)?;
    runtime.set_max_stack_size(JS_STACK);
    let handler = shared.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || handler.must_interrupt())));
    let modules = InMemory(program.modules.clone());
    runtime.set_loader(InMemory(program.modules.clone()), modules);
    let context = Context::full(&runtime).map_err(text)?;
    let local = Rc::new(RefCell::new(Local {
        replies: HashMap::new(),
        timers: BinaryHeap::new(),
    }));

    // `entry` is dropped before the context, and that before the runtime.
    let entry = {
        let local = local.clone();
        context.with(|ctx| {
            let entry = prepare(&ctx, program.glue, program.log, host, local);
            entry.catch(&ctx).map_err(|error| error.to_string())
        })?
    };
    loop {
        if shared.must_interrupt() {
            break;
        }
        let next = local.borrow().timers.peek().map(|Reverse((at, _))| *at);
        let message = match next {
            None => match messages.recv() {
                Ok(message) => Some(message),
                Err(_) => break,
            },
            Some(at) => match messages.recv_timeout(at.saturating_duration_since(Instant::now())) {
                Ok(message) => Some(message),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            },
        };
        shared.enter();
        let result = context.with(|ctx| {
            let result = step(&ctx, &entry, &local, message);
            result.catch(&ctx).map_err(|error| error.to_string())?;
            // Not even the jobs that wait already.
            if shared.must_interrupt() {
                return Ok(());
            }
            ctx.drain_jobs().map_err(|error| error.to_string())
        });
        if !shared.leave() {
            break;
        }
        result?;
    }
    // What still waits is answered with the reason of the end.
    shared.stop(StopReason::Host);
    Ok(())
}

fn prepare<'js>(
    ctx: &Ctx<'js>,
    glue: &str,
    log: Log,
    host: Host,
    local: Rc<RefCell<Local>>,
) -> rquickjs::Result<Entry> {
    let take = move |kind: String, id: f64, name: String, json: String| {
        let work = || host.take(&log, &local, &kind, id as u64, name, json);
        // The engine would turn a panic into an error that JavaScript can catch.
        catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| {
            let reason = StopReason::Broken("mh itself has a bug here".to_string());
            host.shared.stop(reason);
            stopped()
        })
    };
    let raw = Function::new(ctx.clone(), take)?;
    let named = |name: &str| {
        let mut options = EvalOptions::default();
        options.filename = Some(name.to_string());
        options
    };
    let bridge: Function = ctx.eval_with_options(BRIDGE, named("mh:bridge"))?;
    let glue: Function = ctx.eval_with_options(glue, named(GLUE))?;
    let entry: Object = bridge.call((raw, glue))?;
    let save = |name: &str| -> rquickjs::Result<Persistent<Function<'static>>> {
        let function: Function = entry.get(name)?;
        Ok(Persistent::save(ctx, function))
    };
    Ok(Entry {
        invoke: save("invoke")?,
        answer: save("answer")?,
        fire: save("fire")?,
        cancel: save("cancel")?,
    })
}

/// Enters JavaScript for one message, or for the next timer.
fn step<'js>(
    ctx: &Ctx<'js>,
    entry: &Entry,
    local: &RefCell<Local>,
    message: Option<ToJs>,
) -> rquickjs::Result<()> {
    let restore = |function: &Persistent<Function<'static>>| function.clone().restore(ctx);
    match message {
        Some(ToJs::Invoke {
            id,
            function,
            args,
            reply,
        }) => {
            // The caller can have gone away while this waited for its turn.
            if reply.is_closed() {
                return Ok(());
            }
            local.borrow_mut().replies.insert(id, reply);
            restore(&entry.invoke)?.call((id as f64, function, args))
        }
        Some(ToJs::Answer { id, result }) => {
            let is_ok = result.is_ok();
            let json = result.unwrap_or_else(|error| error);
            restore(&entry.answer)?.call((id as f64, is_ok, json))
        }
        Some(ToJs::Cancel(id)) => {
            local.borrow_mut().replies.remove(&id);
            restore(&entry.cancel)?.call((id as f64,))
        }
        Some(ToJs::Wake) => Ok(()),
        None => {
            let due = local.borrow_mut().timers.pop();
            match due {
                Some(Reverse((_, id))) => restore(&entry.fire)?.call((id as f64,)),
                None => Ok(()),
            }
        }
    }
}
