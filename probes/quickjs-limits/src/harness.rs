//! The smallest thing that behaves like `js-host` for one JS plugin.
//!
//! One OS thread and one QuickJS runtime per plugin. The host (tokio) and the
//! plugin thread only share channels and a few atomics. The plugin thread runs
//! an explicit pump: take one message, enter JS, drain the job queue, go back
//! to waiting. The CPU limit is "one pump turn may not stay busy longer than
//! `Limits::cpu`", checked by QuickJS's interrupt handler.

use std::{
    cell::RefCell,
    cmp::Reverse,
    collections::{BinaryHeap, HashMap},
    rc::Rc,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use rquickjs::{
    CatchResultExt, Context, Function, Module, Object, Persistent, Runtime,
    allocator::{Allocator, RustAllocator},
};
use tokio::sync::{mpsc as tmpsc, oneshot, watch};

static START: OnceLock<Instant> = OnceLock::new();

/// Nanoseconds since the process started. Never 0, because 0 means "idle".
pub fn now_ns() -> u64 {
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64 + 1
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub memory: usize,
    pub cpu: Duration,
    pub await_: Duration,
    /// QuickJS's own stack limit. `None` keeps the engine default.
    pub js_stack: Option<usize>,
    /// Stack size of the plugin's OS thread. `None` keeps Rust's default.
    pub thread_stack: Option<usize>,
    /// How far past the CPU limit a turn may run before the host stops
    /// waiting for the interrupt and treats the plugin as aborted.
    pub stuck_grace: Duration,
}

impl Limits {
    /// The probe's defaults: the spec's memory limit, shorter time limits so
    /// the whole run stays quick.
    pub fn probe() -> Self {
        Limits {
            memory: 64 << 20,
            cpu: Duration::from_millis(250),
            await_: Duration::from_millis(400),
            js_stack: Some(1 << 20),
            thread_stack: Some(8 << 20),
            stuck_grace: Duration::from_millis(300),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryCheck {
    /// Only `JS_SetMemoryLimit`. The host is not told when the limit is hit.
    EngineLimit,
    /// A counting allocator that refuses the allocation and raises a flag, so
    /// the host can abort the plugin.
    FlaggingAllocator,
}

pub const R_NONE: u8 = 0;
pub const R_CPU: u8 = 1;
pub const R_MEMORY: u8 = 2;
pub const R_HOST: u8 = 3;
pub const R_ERROR: u8 = 4;

pub fn reason_name(r: u8) -> &'static str {
    match r {
        R_NONE => "none",
        R_CPU => "cpu-limit",
        R_MEMORY => "memory-limit",
        R_HOST => "host-abort",
        R_ERROR => "plugin-error",
        _ => "?",
    }
}

/// State both sides can see without a message.
pub struct Shared {
    pub kill: AtomicBool,
    pub reason: AtomicU8,
    /// 0 while the plugin thread waits for a message, otherwise when the
    /// current pump turn started.
    pub busy_since: AtomicU64,
    pub cpu_limit_ns: u64,
    pub oom: AtomicBool,
    /// How often QuickJS asked "should I stop?".
    pub polls: AtomicU64,
    /// When the interrupt handler first answered "yes".
    pub interrupted_at: AtomicU64,
    /// Messages JS tried to send to the host after the plugin was stopped.
    pub ignored_after_stop: AtomicU64,
}

impl Shared {
    fn new(cpu: Duration) -> Self {
        Shared {
            kill: AtomicBool::new(false),
            reason: AtomicU8::new(R_NONE),
            busy_since: AtomicU64::new(0),
            cpu_limit_ns: cpu.as_nanos() as u64,
            oom: AtomicBool::new(false),
            polls: AtomicU64::new(0),
            interrupted_at: AtomicU64::new(0),
            ignored_after_stop: AtomicU64::new(0),
        }
    }

    pub fn stop(&self, reason: u8) {
        let _ = self
            .reason
            .compare_exchange(R_NONE, reason, Relaxed, Relaxed);
        self.kill.store(true, Relaxed);
    }

    /// The interrupt handler. Once it says "stop" it keeps saying so.
    fn should_interrupt(&self) -> bool {
        self.polls.fetch_add(1, Relaxed);
        let stop = if self.kill.load(Relaxed) {
            true
        } else if self.oom.load(Relaxed) {
            self.stop(R_MEMORY);
            true
        } else {
            let since = self.busy_since.load(Relaxed);
            if since != 0 && now_ns().saturating_sub(since) > self.cpu_limit_ns {
                self.stop(R_CPU);
                true
            } else {
                false
            }
        };
        if stop {
            let _ = self
                .interrupted_at
                .compare_exchange(0, now_ns(), Relaxed, Relaxed);
        }
        stop
    }

    /// True once the plugin must not run any more JS. A refused allocation
    /// and an overlong turn count from the moment they happen: QuickJS asks
    /// the interrupt handler only every 10000 branches and calls, which can
    /// be much later.
    pub fn stopped(&self) -> bool {
        if self.oom.load(Relaxed) {
            self.stop(R_MEMORY);
        }
        if self
            .busy_for()
            .is_some_and(|busy| busy.as_nanos() as u64 > self.cpu_limit_ns)
        {
            self.stop(R_CPU);
        }
        self.kill.load(Relaxed)
    }

    /// How long the current pump turn has been running, if one is.
    pub fn busy_for(&self) -> Option<Duration> {
        match self.busy_since.load(Relaxed) {
            0 => None,
            since => Some(Duration::from_nanos(now_ns().saturating_sub(since))),
        }
    }
}

/// Counts what QuickJS has allocated. Over the limit it refuses and raises
/// `Shared::oom`, which the interrupt handler and the pump turn into an abort.
struct LimitAlloc {
    used: usize,
    limit: usize,
    shared: Arc<Shared>,
}

unsafe impl Allocator for LimitAlloc {
    fn alloc(&mut self, size: usize) -> *mut u8 {
        if self.used.saturating_add(size) > self.limit {
            self.shared.oom.store(true, Relaxed);
            return std::ptr::null_mut();
        }
        let ptr = RustAllocator.alloc(size);
        if !ptr.is_null() {
            self.used += unsafe { RustAllocator::usable_size(ptr) };
        }
        ptr
    }

    fn calloc(&mut self, count: usize, size: usize) -> *mut u8 {
        let total = count.saturating_mul(size);
        if self.used.saturating_add(total) > self.limit {
            self.shared.oom.store(true, Relaxed);
            return std::ptr::null_mut();
        }
        let ptr = RustAllocator.calloc(count, size);
        if !ptr.is_null() {
            self.used += unsafe { RustAllocator::usable_size(ptr) };
        }
        ptr
    }

    unsafe fn dealloc(&mut self, ptr: *mut u8) {
        if ptr.is_null() {
            return;
        }
        unsafe {
            self.used -= RustAllocator::usable_size(ptr);
            RustAllocator.dealloc(ptr);
        }
    }

    unsafe fn realloc(&mut self, ptr: *mut u8, new_size: usize) -> *mut u8 {
        if ptr.is_null() {
            return self.alloc(new_size);
        }
        unsafe {
            let old = RustAllocator::usable_size(ptr);
            if (self.used - old).saturating_add(new_size) > self.limit {
                self.shared.oom.store(true, Relaxed);
                return std::ptr::null_mut();
            }
            let new_ptr = RustAllocator.realloc(ptr, new_size);
            if !new_ptr.is_null() {
                self.used = self.used - old + RustAllocator::usable_size(new_ptr);
            }
            new_ptr
        }
    }

    unsafe fn usable_size(ptr: *mut u8) -> usize {
        unsafe { RustAllocator::usable_size(ptr) }
    }
}

type Reply = oneshot::Sender<Result<String, String>>;

pub enum ToPlugin {
    Invoke {
        id: u64,
        func: String,
        arg: String,
        reply: Reply,
    },
    HostReply {
        id: u64,
        ok: bool,
        json: String,
    },
    /// Report `malloc_size` from the plugin thread.
    Memory(oneshot::Sender<i64>),
    Shutdown,
}

pub enum FromPlugin {
    /// `host.call(name, arg)` from JS. `call_id` is the invocation it came
    /// from, or 0 when it did not come through a call context.
    Call {
        id: u64,
        name: String,
        call_id: u64,
        arg: String,
    },
    Log(String),
}

#[derive(Clone, Debug)]
pub struct ExitReport {
    pub reason: u8,
    pub detail: String,
    /// Time to drop the context and the runtime.
    pub drop_time: Duration,
    pub polls: u64,
}

/// What the plugin thread keeps outside JS.
struct Local {
    replies: HashMap<u64, Reply>,
    timers: BinaryHeap<Reverse<(Instant, u64)>>,
    out: tmpsc::UnboundedSender<FromPlugin>,
}

/// JS side of the bridge. Rust gives it one function, `send`, and gets back
/// the entry points the pump calls. Everything a plugin registers stays in JS,
/// so Rust holds only these few handles.
const PRELUDE: &str = r#"
(function (send) {
  const funcs = new Map();
  const pending = new Map();
  const timers = new Map();
  let nextId = 1;
  const host = {
    register(name, fn) { funcs.set(name, fn); },
    log(msg) { send("log", 0, String(msg), ""); },
    call(name, arg, callId) {
      const id = nextId++;
      return new Promise((resolve, reject) => {
        pending.set(id, { resolve, reject });
        send("call", id, name, JSON.stringify([callId || 0, arg === undefined ? null : arg]));
      });
    },
  };
  globalThis.setTimeout = (fn, ms) => {
    const id = nextId++;
    timers.set(id, fn);
    send("timer", id, "", String(ms | 0));
    return id;
  };
  globalThis.clearTimeout = (id) => { timers.delete(id); };
  const settle = (callId, p) => p.then(
    (v) => send("result", callId, "ok", JSON.stringify(v === undefined ? null : v)),
    (e) => send("result", callId, "err", String(e)),
  );
  return {
    load(evaluated, ns) {
      settle(0, evaluated.then(() => {
        if (typeof ns.default !== "function") throw new Error("no default export");
        return ns.default(host);
      }));
    },
    invoke(callId, name, argJson) {
      let p;
      try {
        const fn = funcs.get(name);
        if (!fn) throw new Error("no such function: " + name);
        const cx = { call: (n, a) => host.call(n, a, callId) };
        p = Promise.resolve(fn(JSON.parse(argJson), cx));
      } catch (e) {
        p = Promise.reject(e);
      }
      settle(callId, p);
    },
    resolve(id, ok, json) {
      const p = pending.get(id);
      if (!p) return;
      pending.delete(id);
      if (ok) p.resolve(JSON.parse(json)); else p.reject(new Error(json));
    },
    fire(id) {
      const fn = timers.get(id);
      if (!fn) return;
      timers.delete(id);
      fn();
    },
  };
})
"#;

struct Entry {
    invoke: Persistent<Function<'static>>,
    resolve: Persistent<Function<'static>>,
    fire: Persistent<Function<'static>>,
}

fn host_send(
    local: &Rc<RefCell<Local>>,
    shared: &Shared,
    kind: &str,
    id: u64,
    a: String,
    b: String,
) {
    // An interrupt can turn into an ordinary rejection (see the
    // `engine_uncatchable` scenario), so JS may still run for a moment after
    // the plugin was stopped. Nothing it says from then on counts.
    if shared.stopped() {
        shared.ignored_after_stop.fetch_add(1, Relaxed);
        return;
    }
    let mut local = local.borrow_mut();
    match kind {
        "log" => {
            let _ = local.out.send(FromPlugin::Log(a));
        }
        "call" => {
            // b is JSON: [callId, arg]
            let (call_id, arg) = split_call(&b);
            let _ = local.out.send(FromPlugin::Call {
                id,
                name: a,
                call_id,
                arg,
            });
        }
        "timer" => {
            let ms: u64 = b.parse().unwrap_or(0);
            local
                .timers
                .push(Reverse((Instant::now() + Duration::from_millis(ms), id)));
        }
        "result" => {
            if let Some(reply) = local.replies.remove(&id) {
                let _ = reply.send(if a == "ok" { Ok(b) } else { Err(b) });
            }
        }
        _ => {}
    }
}

/// Splits `[<number>,<json>]` without a JSON parser.
fn split_call(json: &str) -> (u64, String) {
    let inner = json
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or("0,null");
    match inner.split_once(',') {
        Some((id, arg)) => (id.trim().parse().unwrap_or(0), arg.to_owned()),
        None => (0, "null".to_owned()),
    }
}

fn plugin_thread(
    source: String,
    limits: Limits,
    memory_check: MemoryCheck,
    rx: mpsc::Receiver<ToPlugin>,
    out: tmpsc::UnboundedSender<FromPlugin>,
    shared: Arc<Shared>,
    load_reply: Reply,
) -> ExitReport {
    let rt = match memory_check {
        MemoryCheck::EngineLimit => Runtime::new(),
        MemoryCheck::FlaggingAllocator => Runtime::new_with_alloc(LimitAlloc {
            used: 0,
            limit: limits.memory,
            shared: shared.clone(),
        }),
    }
    .expect("create runtime");
    if memory_check == MemoryCheck::EngineLimit {
        rt.set_memory_limit(limits.memory);
    }
    if let Some(stack) = limits.js_stack {
        rt.set_max_stack_size(stack);
    }
    {
        let shared = shared.clone();
        rt.set_interrupt_handler(Some(Box::new(move || shared.should_interrupt())));
    }
    let ctx = Context::full(&rt).expect("create context");

    let local = Rc::new(RefCell::new(Local {
        replies: HashMap::new(),
        timers: BinaryHeap::new(),
        out,
    }));
    local.borrow_mut().replies.insert(0, load_reply);

    // Loading the module is the first pump turn.
    shared.busy_since.store(now_ns(), Relaxed);
    let entry: Result<Entry, String> = ctx.with(|ctx| {
        let run = || -> rquickjs::Result<Entry> {
            let send = {
                let local = local.clone();
                let shared = shared.clone();
                Function::new(
                    ctx.clone(),
                    move |kind: String, id: f64, a: String, b: String| {
                        host_send(&local, &shared, &kind, id as u64, a, b)
                    },
                )?
            };
            let glue: Function = ctx.eval(PRELUDE)?;
            let api: Object = glue.call((send,))?;
            let load: Function = api.get("load")?;
            let entry = Entry {
                invoke: Persistent::save(&ctx, api.get::<_, Function>("invoke")?),
                resolve: Persistent::save(&ctx, api.get::<_, Function>("resolve")?),
                fire: Persistent::save(&ctx, api.get::<_, Function>("fire")?),
            };
            let (module, evaluated) = Module::declare(ctx.clone(), "plugin.js", source)?.eval()?;
            load.call::<_, ()>((evaluated, module.namespace()?))?;
            Ok(entry)
        };
        let entry = run().catch(&ctx).map_err(|e| e.to_string())?;
        if shared.stopped() {
            return Err("stopped while loading".to_owned());
        }
        ctx.drain_jobs().map_err(|e| format!("job failed: {e}"))?;
        if shared.stopped() {
            return Err("stopped while loading".to_owned());
        }
        Ok(entry)
    });
    shared.busy_since.store(0, Relaxed);

    let mut detail = String::new();
    let entry = match entry {
        Ok(entry) => Some(entry),
        Err(message) => {
            detail = message;
            if shared.oom.load(Relaxed) {
                shared.stop(R_MEMORY);
            }
            shared.stop(R_ERROR);
            None
        }
    };

    if let Some(entry) = &entry {
        loop {
            if shared.stopped() {
                break;
            }

            // Wait for the next message or the next timer.
            let next_timer = local.borrow().timers.peek().map(|Reverse((at, _))| *at);
            let message = match next_timer {
                Some(at) => {
                    let now = Instant::now();
                    if at <= now {
                        None
                    } else {
                        match rx.recv_timeout(at - now) {
                            Ok(message) => Some(message),
                            Err(mpsc::RecvTimeoutError::Timeout) => None,
                            Err(mpsc::RecvTimeoutError::Disconnected) => {
                                shared.stop(R_HOST);
                                break;
                            }
                        }
                    }
                }
                None => match rx.recv() {
                    Ok(message) => Some(message),
                    Err(_) => {
                        shared.stop(R_HOST);
                        break;
                    }
                },
            };

            match message {
                Some(ToPlugin::Shutdown) => {
                    shared.stop(R_HOST);
                    break;
                }
                Some(ToPlugin::Memory(reply)) => {
                    let _ = reply.send(rt.memory_usage().malloc_size);
                    continue;
                }
                _ => {}
            }

            // One pump turn: this is the unit the CPU limit applies to.
            shared.busy_since.store(now_ns(), Relaxed);
            let turn: Result<(), String> = ctx.with(|ctx| {
                let call = || -> rquickjs::Result<()> {
                    match message {
                        Some(ToPlugin::Invoke {
                            id,
                            func,
                            arg,
                            reply,
                        }) => {
                            local.borrow_mut().replies.insert(id, reply);
                            let invoke = entry.invoke.clone().restore(&ctx)?;
                            invoke.call::<_, ()>((id as f64, func, arg))
                        }
                        Some(ToPlugin::HostReply { id, ok, json }) => {
                            let resolve = entry.resolve.clone().restore(&ctx)?;
                            resolve.call::<_, ()>((id as f64, ok, json))
                        }
                        Some(ToPlugin::Shutdown) | Some(ToPlugin::Memory(_)) => Ok(()),
                        None => {
                            let due = local.borrow_mut().timers.pop();
                            match due {
                                Some(Reverse((_, id))) => {
                                    let fire = entry.fire.clone().restore(&ctx)?;
                                    fire.call::<_, ()>((id as f64,))
                                }
                                None => Ok(()),
                            }
                        }
                    }
                };
                call().catch(&ctx).map_err(|e| e.to_string())?;
                // Once stopped, run no more JS: not even the queued jobs.
                if shared.stopped() {
                    return Err("stopped before the job queue was drained".to_owned());
                }
                ctx.drain_jobs().map_err(|e| format!("job failed: {e}"))
            });
            // Checked while the turn's start time is still set: a turn that
            // ran over the limit ends the plugin even when the interrupt
            // handler was never asked.
            let stopped = shared.stopped();
            shared.busy_since.store(0, Relaxed);
            if stopped && turn.is_ok() {
                detail = "the turn ran past the limit without an interrupt".to_owned();
                break;
            }

            if let Err(message) = turn {
                detail = message;
                // An interrupt already set the reason, and a refused
                // allocation explains whatever error followed it. Anything
                // else that escapes the bridge is the plugin's own failure.
                if shared.oom.load(Relaxed) {
                    shared.stop(R_MEMORY);
                }
                shared.stop(R_ERROR);
                break;
            }
        }
    }

    // Teardown. Every JS handle held by Rust has to go before the runtime.
    let started = Instant::now();
    drop(entry);
    local.borrow_mut().replies.clear();
    drop(ctx);
    drop(rt);
    ExitReport {
        reason: shared.reason.load(Relaxed),
        detail,
        drop_time: started.elapsed(),
        polls: shared.polls.load(Relaxed),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    /// The await limit ran out.
    Timeout,
    /// The plugin was aborted or its thread ended.
    Aborted(String),
    /// The JS function threw or its promise rejected.
    Js(String),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Timeout => write!(f, "Timeout"),
            CallError::Aborted(why) => write!(f, "Aborted({why})"),
            CallError::Js(message) => write!(f, "Js({message})"),
        }
    }
}

pub struct Teardown {
    pub exited: bool,
    pub waited: Duration,
    pub report: Option<ExitReport>,
}

/// The host's handle to one plugin.
pub struct Plugin {
    tx: mpsc::Sender<ToPlugin>,
    pub shared: Arc<Shared>,
    exit: watch::Receiver<Option<ExitReport>>,
    /// Set by the host when it gives the plugin up: on abort, and when the
    /// watchdog sees a turn run past the CPU limit plus the grace time.
    /// Callers stop waiting at once; the thread may still be running.
    given_up: watch::Sender<bool>,
    join: Mutex<Option<thread::JoinHandle<()>>>,
    next_id: AtomicU64,
    pub limits: Limits,
    /// Per invocation: how many tool calls it is waiting for right now.
    pauses: Arc<Mutex<HashMap<u64, watch::Sender<u32>>>>,
    pub logs: Arc<Mutex<Vec<String>>>,
    load: Mutex<Option<oneshot::Receiver<Result<String, String>>>>,
}

impl Plugin {
    pub fn spawn(source: &str, limits: Limits, memory_check: MemoryCheck) -> Arc<Plugin> {
        let (tx, rx) = mpsc::channel();
        let (out_tx, mut out_rx) = tmpsc::unbounded_channel();
        let (exit_tx, exit_rx) = watch::channel(None);
        let (load_tx, load_rx) = oneshot::channel();
        let shared = Arc::new(Shared::new(limits.cpu));
        let pauses: Arc<Mutex<HashMap<u64, watch::Sender<u32>>>> = Arc::default();
        let logs: Arc<Mutex<Vec<String>>> = Arc::default();

        let mut builder = thread::Builder::new().name("js-plugin".into());
        if let Some(stack) = limits.thread_stack {
            builder = builder.stack_size(stack);
        }
        let join = {
            let source = source.to_owned();
            let shared = shared.clone();
            builder
                .spawn(move || {
                    let report =
                        plugin_thread(source, limits, memory_check, rx, out_tx, shared, load_tx);
                    let _ = exit_tx.send(Some(report));
                })
                .expect("spawn plugin thread")
        };

        // The host's side of `host.call` and `host.log`.
        {
            let tx = tx.clone();
            let pauses = pauses.clone();
            let logs = logs.clone();
            tokio::spawn(async move {
                while let Some(message) = out_rx.recv().await {
                    match message {
                        FromPlugin::Log(line) => logs.lock().unwrap().push(line),
                        FromPlugin::Call {
                            id,
                            name,
                            call_id,
                            arg,
                        } => {
                            let tx = tx.clone();
                            let pauses = pauses.clone();
                            tokio::spawn(async move {
                                host_call(tx, pauses, id, name, call_id, arg).await;
                            });
                        }
                    }
                }
            });
        }

        let (given_up, _) = watch::channel(false);

        // The watchdog. QuickJS asks the interrupt handler every 10000
        // branches and calls, which can be very late when the plugin spends
        // its time inside built-ins. The host does not wait for that.
        {
            let shared = shared.clone();
            let given_up = given_up.clone();
            let mut exit = exit_rx.clone();
            let over = limits.cpu + limits.stuck_grace;
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_millis(25));
                loop {
                    tokio::select! {
                        _ = exit.wait_for(|report| report.is_some()) => break,
                        _ = tick.tick() => {
                            if shared.busy_for().is_some_and(|busy| busy > over) {
                                shared.stop(R_CPU);
                                given_up.send_replace(true);
                                break;
                            }
                        }
                    }
                }
            });
        }

        Arc::new(Plugin {
            tx,
            shared,
            exit: exit_rx,
            given_up,
            join: Mutex::new(Some(join)),
            next_id: AtomicU64::new(1),
            limits,
            pauses,
            logs,
            load: Mutex::new(Some(load_rx)),
        })
    }

    /// Waits for the module to evaluate and `apply` to finish.
    pub async fn load(&self) -> Result<String, CallError> {
        let reply = self.load.lock().unwrap().take().expect("load once");
        let (_keep, paused) = watch::channel(0u32);
        self.wait_reply(reply, paused).await
    }

    pub async fn invoke(&self, func: &str, arg: &str) -> Result<String, CallError> {
        if self.shared.kill.load(Relaxed) {
            return Err(CallError::Aborted(self.exit_reason()));
        }
        let id = self.next_id.fetch_add(1, Relaxed);
        let (reply_tx, reply_rx) = oneshot::channel();
        let (pause_tx, pause_rx) = watch::channel(0u32);
        self.pauses.lock().unwrap().insert(id, pause_tx);
        let sent = self.tx.send(ToPlugin::Invoke {
            id,
            func: func.to_owned(),
            arg: arg.to_owned(),
            reply: reply_tx,
        });
        let result = match sent {
            Ok(()) => self.wait_reply(reply_rx, pause_rx).await,
            Err(_) => Err(CallError::Aborted(self.exit_reason())),
        };
        self.pauses.lock().unwrap().remove(&id);
        result
    }

    fn exit_reason(&self) -> String {
        match &*self.exit.borrow() {
            Some(report) => reason_name(report.reason).to_owned(),
            None => reason_name(self.shared.reason.load(Relaxed)).to_owned(),
        }
    }

    /// The await limit. Its clock stops while the invocation waits for a tool
    /// call, because that wait can include a human approving the call.
    async fn wait_reply(
        &self,
        mut reply: oneshot::Receiver<Result<String, String>>,
        mut paused: watch::Receiver<u32>,
    ) -> Result<String, CallError> {
        let mut exit = self.exit.clone();
        let mut given_up = self.given_up.subscribe();
        let mut left = self.limits.await_;
        loop {
            let is_paused = *paused.borrow_and_update() > 0;
            let started = Instant::now();
            tokio::select! {
                biased;
                settled = &mut reply => {
                    return match settled {
                        Ok(Ok(json)) => Ok(json),
                        Ok(Err(message)) => Err(CallError::Js(message)),
                        Err(_) => Err(CallError::Aborted(self.exit_reason())),
                    };
                }
                _ = exit.wait_for(|report| report.is_some()) => {
                    return Err(CallError::Aborted(self.exit_reason()));
                }
                _ = given_up.wait_for(|gone| *gone) => {
                    return Err(CallError::Aborted(self.exit_reason()));
                }
                changed = paused.changed() => {
                    if !is_paused {
                        left = left.saturating_sub(started.elapsed());
                    }
                    if changed.is_err() {
                        // No more pause updates will come; keep the clock running.
                        let (_keep, never) = watch::channel(0u32);
                        paused = never;
                    }
                }
                _ = tokio::time::sleep(left), if !is_paused => {
                    return Err(CallError::Timeout);
                }
            }
        }
    }

    pub async fn memory(&self) -> Option<i64> {
        let (tx, rx) = oneshot::channel();
        self.tx.send(ToPlugin::Memory(tx)).ok()?;
        tokio::time::timeout(Duration::from_secs(5), rx)
            .await
            .ok()?
            .ok()
    }

    /// Waits until the plugin thread has ended on its own, up to `grace`.
    pub async fn wait_exit(&self, grace: Duration) -> Teardown {
        let started = Instant::now();
        let mut exit = self.exit.clone();
        let exited = tokio::time::timeout(grace, exit.wait_for(|report| report.is_some()))
            .await
            .is_ok();
        let report = exit.borrow().clone();
        if exited && let Some(handle) = self.join.lock().unwrap().take() {
            // The thread sent its report as its last act, so this is short.
            let _ = handle.join();
        }
        Teardown {
            exited,
            waited: started.elapsed(),
            report,
        }
    }

    /// The host's abort: raise the flag, wake the thread, wait up to `grace`.
    /// When the thread does not end in time it is left to finish by itself.
    pub async fn abort(&self, grace: Duration) -> Teardown {
        self.shared.stop(R_HOST);
        self.given_up.send_replace(true);
        let _ = self.tx.send(ToPlugin::Shutdown);
        self.wait_exit(grace).await
    }

    pub fn log_lines(&self) -> Vec<String> {
        self.logs.lock().unwrap().clone()
    }
}

/// What `host.call` can reach in this probe.
async fn host_call(
    tx: mpsc::Sender<ToPlugin>,
    pauses: Arc<Mutex<HashMap<u64, watch::Sender<u32>>>>,
    id: u64,
    name: String,
    call_id: u64,
    arg: String,
) {
    let millis = || Duration::from_millis(arg.trim().parse().unwrap_or(0));
    let reply = match name.as_str() {
        "echo" => Some((true, arg.clone())),
        "sleep" => {
            tokio::time::sleep(millis()).await;
            Some((true, arg.clone()))
        }
        // A tool call: the calling invocation's await clock stops meanwhile.
        "tool" => {
            let bump = |by: i32| {
                if let Some(pause) = pauses.lock().unwrap().get(&call_id) {
                    pause.send_modify(|count| *count = (*count as i32 + by) as u32);
                }
            };
            bump(1);
            tokio::time::sleep(millis()).await;
            bump(-1);
            Some((true, arg.clone()))
        }
        "fail" => Some((false, "host said no".to_owned())),
        "never" => None,
        _ => Some((false, format!("unknown host call: {name}"))),
    };
    if let Some((ok, json)) = reply {
        let _ = tx.send(ToPlugin::HostReply { id, ok, json });
    }
}

/// Process-wide numbers from /proc.
pub fn proc_status(field: &str) -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find(|line| line.starts_with(field))?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

pub fn thread_count() -> u64 {
    proc_status("Threads:").unwrap_or(0)
}

pub fn rss_mb() -> f64 {
    proc_status("VmRSS:").unwrap_or(0) as f64 / 1024.0
}

pub fn peak_rss_mb() -> f64 {
    proc_status("VmHWM:").unwrap_or(0) as f64 / 1024.0
}
