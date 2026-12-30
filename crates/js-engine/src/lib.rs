//! One JavaScript program on its own thread, with limits that the host enforces.
//!
//! The host never waits for the cooperation of the program: it stops it, answers all
//! callers at once, and leaves a thread that is stuck inside the engine alone. That is
//! safe because nothing of the host is on that thread. The measurements behind this are
//! in `plans/milestones.md`, the rules in `plans/plugins.md`.

mod memory;
mod state;
mod thread;

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc as std_mpsc};
use std::time::Duration;

use futures_util::StreamExt as _;
use futures_util::future::BoxFuture;
use futures_util::stream::FuturesUnordered;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use crate::state::Shared;
use crate::thread::ToJs;

/// How long [`Engine::close`] waits for the thread.
const LAST_WAIT: Duration = Duration::from_millis(300);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// In bytes. About two thirds of it can be used: garbage counts until it is
    /// collected.
    pub memory: usize,
    /// How long JavaScript can run without a pause.
    pub cpu: Duration,
    /// How long after `cpu` the host stops waiting for the engine to notice.
    pub grace: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            memory: 64 << 20,
            cpu: Duration::from_secs(1),
            grace: Duration::from_millis(300),
        }
    }
}

/// The modules of a program by their names, like `index.js` or `lib/words.js`.
pub type Modules = BTreeMap<String, String>;

/// Takes what the program writes. It is called on the thread of the program, so it must
/// not own anything that has to go away with the program.
pub type Log = Box<dyn Fn(Level, String) + Send>;

pub struct Program {
    /// A script whose value is a function. It gets the object `host` of `bridge.js`, and
    /// defines the functions that [`Engine::invoke`] can call.
    pub glue: &'static str,
    pub modules: Arc<Modules>,
    pub log: Log,
}

/// The names that a module can have which `specifier` means in the module `base`: the
/// extension can be left out. `None` means that it is outside of the program.
pub fn candidates(base: &str, specifier: &str) -> Option<[String; 3]> {
    let mut path: Vec<&str> = base.split('/').collect();
    path.pop();
    for part in specifier.split('/') {
        match part {
            "." | "" => {}
            ".." => drop(path.pop()?),
            part => path.push(part),
        }
    }
    let path = path.join("/");
    Some([path.clone(), format!("{path}.ts"), format!("{path}.js")])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    fn parse(name: &str) -> Self {
        match name {
            "debug" => Self::Debug,
            "warn" => Self::Warn,
            "error" => Self::Error,
            _ => Self::Info,
        }
    }
}

/// What the program can ask for. All of it runs on the threads of the host.
pub trait Host: Send + Sync + 'static {
    /// The program stands still until this returns, so it must be quick.
    fn now(&self, name: &str, args: Value) -> Result<Value, String>;
    /// A promise. It is dropped when the program ends.
    fn later(&self, name: String, args: Value) -> BoxFuture<'static, Result<Value, String>>;
}

/// Why the program does not run any more.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StopReason {
    #[error("it ran for more than {0:?} without a pause")]
    Cpu(Duration),
    #[error("it needed more than {} MB of memory", .0 >> 20)]
    Memory(usize),
    #[error("it was stopped")]
    Host,
    #[error("{0}")]
    Broken(String),
}

/// An error that JavaScript threw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thrown {
    pub message: String,
    /// Where it was thrown. It can be empty.
    pub stack: String,
}

impl Thrown {
    fn new(message: String) -> Self {
        Self {
            message,
            stack: String::new(),
        }
    }

    fn from_json(json: &str) -> Self {
        let value: Value = serde_json::from_str(json).unwrap_or_default();
        let text = |key: &str| value[key].as_str().unwrap_or_default().to_string();
        Self {
            message: text("message"),
            stack: text("stack"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InvokeError {
    #[error("{}", .0.message)]
    Thrown(Thrown),
    #[error("there was no result after {0:?}")]
    Timeout(Duration),
    #[error("the program does not run any more: {0}")]
    Stopped(StopReason),
}

/// Runs the calls that one invocation makes with `cx.call`.
pub type OnCall =
    Arc<dyn Fn(String, Value) -> BoxFuture<'static, Result<Value, String>> + Send + Sync>;

#[derive(Default)]
pub struct InvokeOpts {
    /// How long to wait for the result. The time of [`Self::on_call`] does not count,
    /// because the user can have to approve such a call.
    pub limit: Option<Duration>,
    /// Without it, `cx.call` throws an error.
    pub on_call: Option<OnCall>,
}

enum FromJs {
    Now {
        name: String,
        args: String,
        reply: std_mpsc::Sender<String>,
    },
    Later {
        id: u64,
        name: String,
        args: String,
    },
}

/// One `cx.call`.
struct Nested {
    /// Names the promise that waits for it.
    id: u64,
    name: String,
    args: Value,
}

type Invocations = Arc<Mutex<HashMap<u64, mpsc::UnboundedSender<Nested>>>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The JSON comes from the engine, so only its depth can be wrong.
fn parse(json: &str) -> Result<Value, String> {
    serde_json::from_str(json).map_err(|error| format!("the value cannot be used: {error}"))
}

/// A program that runs. All clones are the same one.
#[derive(Clone)]
pub struct Engine {
    to_js: std_mpsc::Sender<ToJs>,
    shared: Arc<Shared>,
    invocations: Invocations,
    last: Arc<AtomicU64>,
}

impl Engine {
    /// Starts the thread. `name` is for the operating system.
    ///
    /// The returned future runs the host side: the answers of `host`, and the watchdog.
    /// It ends with the program, and the program ends when it is dropped.
    pub fn start(
        name: &str,
        program: Program,
        limits: Limits,
        host: Arc<dyn Host>,
    ) -> io::Result<(Self, impl Future<Output = ()> + Send + use<>)> {
        let (to_js, messages) = std_mpsc::channel();
        let (out, from_js) = mpsc::unbounded_channel();
        let engine = Self {
            to_js: to_js.clone(),
            shared: Arc::new(Shared::new(limits)),
            invocations: Arc::default(),
            last: Arc::default(),
        };
        let side = thread::Host {
            out,
            to_js,
            invocations: engine.invocations.clone(),
            shared: engine.shared.clone(),
        };
        // Nobody joins the thread: it can be stuck for a long time.
        std::thread::Builder::new()
            .name(name.to_string())
            .stack_size(thread::THREAD_STACK)
            .spawn(move || thread::run(program, limits.memory, side, messages))?;
        let running = Running(engine.clone());
        let driver = running.drive(host, from_js);
        Ok((engine, driver))
    }

    /// Settles a promise.
    fn answer(&self, id: u64, result: Result<Value, String>) {
        let result = match result {
            Ok(value) => Ok(value.to_string()),
            Err(error) => Err(Value::String(error).to_string()),
        };
        let _ = self.to_js.send(ToJs::Answer { id, result });
    }

    /// Calls a function that the glue defined, and waits for its promise.
    ///
    /// Dropping the returned future ends the call for the host: its `cx.call`s are
    /// dropped, and later ones throw. The JavaScript itself goes on until it waits.
    pub async fn invoke(
        &self,
        function: &str,
        args: Value,
        opts: InvokeOpts,
    ) -> Result<Value, InvokeError> {
        let id = self.last.fetch_add(1, Ordering::Relaxed) + 1;
        let (send, mut nested) = mpsc::unbounded_channel();
        if opts.on_call.is_some() {
            lock(&self.invocations).insert(id, send);
        }
        let mut entered = Entered {
            engine: self,
            id,
            is_done: false,
        };
        let (reply, mut result) = oneshot::channel();
        let _ = self.to_js.send(ToJs::Invoke {
            id,
            function: function.to_string(),
            args: args.to_string(),
            reply,
        });
        let mut calls = FuturesUnordered::new();
        let mut left = opts.limit.unwrap_or_default();
        loop {
            let (is_waiting, since) = (!calls.is_empty(), Instant::now());
            tokio::select! {
                biased;
                result = &mut result => match result {
                    Ok(result) => {
                        entered.is_done = calls.is_empty();
                        let result = result.and_then(|json| parse(&json).map_err(Thrown::new));
                        return result.map_err(InvokeError::Thrown);
                    }
                    // The thread is at its end.
                    Err(_) => return Err(InvokeError::Stopped(self.stopped().await)),
                },
                reason = self.shared.stopped() => return Err(InvokeError::Stopped(reason)),
                Some(Nested { id, name, args }) = nested.recv(), if opts.on_call.is_some() => {
                    let work = opts.on_call.as_ref().map(|on_call| on_call(name, args));
                    calls.extend(work.map(|work| async move { (id, work.await) }));
                }
                Some((id, result)) = calls.next(), if is_waiting => self.answer(id, result),
                () = tokio::time::sleep(left), if opts.limit.is_some() && !is_waiting => {
                    return Err(InvokeError::Timeout(opts.limit.unwrap_or_default()));
                }
            }
            if !is_waiting {
                left = left.saturating_sub(since.elapsed());
            }
        }
    }

    /// Why the program ended, when it has.
    pub async fn stopped(&self) -> StopReason {
        self.shared.stopped().await
    }

    pub fn stop_reason(&self) -> Option<StopReason> {
        self.shared.stop_reason()
    }

    /// Ends the program. All callers get an error at once.
    pub fn stop(&self) {
        self.shared.stop(StopReason::Host);
        let _ = self.to_js.send(ToJs::Wake);
    }

    /// Whether the thread has ended. It can be stuck in the engine after [`Self::stop`].
    pub fn has_ended(&self) -> bool {
        self.shared.has_ended()
    }

    /// Stops the program and waits a short time for its thread. Returns whether the
    /// thread has ended.
    pub async fn close(&self) -> bool {
        self.stop();
        let ended = tokio::time::timeout(LAST_WAIT, self.shared.ended()).await;
        ended.is_ok()
    }
}

/// Stops the program when it is dropped.
struct Running(Engine);

impl Running {
    async fn drive(self, host: Arc<dyn Host>, mut from_js: mpsc::UnboundedReceiver<FromJs>) {
        let answers = async {
            let mut promises = FuturesUnordered::new();
            loop {
                tokio::select! {
                    message = from_js.recv() => match message {
                        None => return,
                        Some(FromJs::Now { name, args, reply }) => {
                            let answer = parse(&args).and_then(|args| host.now(&name, args));
                            let answer = match answer {
                                Ok(value) => serde_json::json!({ "ok": value }),
                                Err(error) => serde_json::json!({ "error": error }),
                            };
                            let _ = reply.send(answer.to_string());
                        }
                        Some(FromJs::Later { id, name, args }) => match parse(&args) {
                            Ok(args) => {
                                let work = host.later(name, args);
                                promises.push(async move { (id, work.await) });
                            }
                            Err(error) => self.0.answer(id, Err(error)),
                        },
                    },
                    Some((id, result)) = promises.next() => self.0.answer(id, result),
                }
            }
        };
        tokio::select! {
            () = answers => {}
            () = state::watch(&self.0.shared) => {}
            _ = self.0.shared.stopped() => {}
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// An invocation in progress.
struct Entered<'a> {
    engine: &'a Engine,
    id: u64,
    /// JavaScript has nothing left that waits for it.
    is_done: bool,
}

impl Drop for Entered<'_> {
    fn drop(&mut self) {
        lock(&self.engine.invocations).remove(&self.id);
        if !self.is_done {
            let _ = self.engine.to_js.send(ToJs::Cancel(self.id));
        }
    }
}
