//! Questions to the engine itself, without the plugin harness.

use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

use rquickjs::{CatchResultExt, Coerced, Context, Function, Persistent, Runtime};

use crate::{Report, harness::peak_rss_mb};

/// A runtime whose interrupt handler fires once, when `deadline` passes.
pub struct Engine {
    pub rt: Runtime,
    pub ctx: Context,
    deadline: Rc<Cell<Option<Instant>>>,
}

impl Engine {
    pub fn new(memory: usize, js_stack: Option<usize>) -> Engine {
        let rt = Runtime::new().expect("runtime");
        if memory > 0 {
            rt.set_memory_limit(memory);
        }
        if let Some(stack) = js_stack {
            rt.set_max_stack_size(stack);
        }
        let deadline: Rc<Cell<Option<Instant>>> = Rc::default();
        {
            let deadline = deadline.clone();
            rt.set_interrupt_handler(Some(Box::new(move || match deadline.get() {
                Some(at) if Instant::now() >= at => {
                    deadline.set(None);
                    true
                }
                _ => false,
            })));
        }
        let ctx = Context::full(&rt).expect("context");
        Engine { rt, ctx, deadline }
    }

    pub fn arm(&self, after: Duration) {
        self.deadline.set(Some(Instant::now() + after));
    }

    pub fn disarm(&self) {
        self.deadline.set(None);
    }

    /// Evaluates a script and turns its value into a string.
    pub fn eval(&self, code: &str) -> Result<String, String> {
        self.ctx.with(|ctx| {
            ctx.eval::<Coerced<String>, _>(code)
                .catch(&ctx)
                .map(|value| value.0)
                .map_err(|e| e.to_string().trim().to_owned())
        })
    }

    pub fn drain(&self) -> Result<(), String> {
        self.ctx
            .with(|ctx| ctx.drain_jobs().map_err(|e| format!("job failed: {e}")))
    }
}

fn short(text: &str) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    if line.chars().count() > 110 {
        format!("{}…", line.chars().take(110).collect::<String>())
    } else {
        line.to_owned()
    }
}

fn show(result: &Result<String, String>) -> String {
    match result {
        Ok(value) => format!("ok: {}", short(value)),
        Err(error) => format!("threw: {}", short(error)),
    }
}

/// Can JS see an interrupt and keep going?
pub fn uncatchable(report: &mut Report) {
    let limit = Duration::from_millis(60);

    // try / catch / finally around a loop.
    let engine = Engine::new(64 << 20, None);
    engine.arm(limit);
    let run = engine.eval(
        r#"globalThis.seen = [];
           try { for (;;) {} } catch (e) { seen.push("catch"); } finally { seen.push("finally"); }
           "eval returned""#,
    );
    engine.disarm();
    let seen = engine.eval("seen.join(',')").unwrap_or_default();
    report.fact("sync loop in try/catch/finally", show(&run));
    report.fact(
        "  handlers that ran",
        if seen.is_empty() { "none" } else { &seen },
    );
    report.check(
        "try/catch/finally cannot stop an interrupt",
        run.is_err() && seen.is_empty(),
    );

    // An async function that loops before its first await.
    let engine = Engine::new(64 << 20, None);
    engine.arm(limit);
    let run = engine.eval(
        r#"globalThis.seen = [];
           async function spin() { for (;;) {} }
           spin().then(() => seen.push("then"), (e) => seen.push("rejection handler: " + e));
           seen.push("statement after the call");
           "eval returned""#,
    );
    engine.disarm();
    let drained = engine.drain();
    let seen = engine.eval("seen.join(' | ')").unwrap_or_default();
    report.fact("async function, loop before first await", show(&run));
    report.fact("  then drain_jobs", format!("{drained:?}"));
    report.fact(
        "  JS that ran afterwards",
        if seen.is_empty() { "none" } else { &seen },
    );
    let async_sync_part_swallowed = run.is_ok();

    // The same loop after an await, so it runs as a job.
    let engine = Engine::new(64 << 20, None);
    let run = engine.eval(
        r#"globalThis.seen = [];
           async function spin() { await null; for (;;) {} }
           spin().then(() => seen.push("then"), (e) => seen.push("rejection handler: " + e));
           "eval returned""#,
    );
    engine.arm(limit);
    let drained = engine.drain();
    engine.disarm();
    let drained_again = engine.drain();
    let seen = engine.eval("seen.join(' | ')").unwrap_or_default();
    report.fact("async function, loop inside a job", show(&run));
    report.fact("  drain_jobs while it loops", format!("{drained:?}"));
    report.fact("  drain_jobs again", format!("{drained_again:?}"));
    report.fact(
        "  JS that ran afterwards",
        if seen.is_empty() { "none" } else { &seen },
    );
    let job_swallowed = !seen.is_empty();

    // A Promise executor: the constructor catches what the executor throws.
    let engine = Engine::new(64 << 20, None);
    engine.arm(limit);
    let run = engine.eval(
        r#"globalThis.seen = [];
           const p = new Promise(() => { for (;;) {} });
           seen.push("statement after the constructor");
           p.catch((e) => seen.push("rejection handler: " + e));
           "eval returned""#,
    );
    engine.disarm();
    let drained = engine.drain();
    let seen = engine.eval("seen.join(' | ')").unwrap_or_default();
    report.fact("loop inside a Promise executor", show(&run));
    report.fact("  then drain_jobs", format!("{drained:?}"));
    report.fact(
        "  JS that ran afterwards",
        if seen.is_empty() { "none" } else { &seen },
    );
    let ctor_swallowed = run.is_ok();

    report.fact(
        "an interrupt can turn into an ordinary rejection",
        format!(
            "async function: {async_sync_part_swallowed}, promise job: {job_swallowed}, Promise executor: {ctor_swallowed}"
        ),
    );
}

struct NativeOp {
    name: &'static str,
    /// Builds the input. `@N` is replaced by the size, here and in `op`.
    prep: &'static str,
    op: &'static str,
    sizes: &'static [u64],
}

const NATIVE_OPS: &[NativeOp] = &[
    NativeOp {
        name: "JS loop (baseline)",
        prep: "0",
        op: "for (;;) {}",
        sizes: &[1],
    },
    NativeOp {
        name: "regex backtracking",
        prep: "globalThis.s = 'a'.repeat(@N) + '!'; 0",
        op: "/^(a+)+$/.test(s)",
        sizes: &[26, 30, 34],
    },
    NativeOp {
        name: "sort with JS comparator",
        prep: "globalThis.a = []; let x = 1; for (let i = 0; i < @N; i++) { x = (x * 1103515245 + 12345) % 2147483648; a.push(x); } 0",
        op: "a.sort((p, q) => p - q).length",
        sizes: &[400_000, 1_600_000],
    },
    NativeOp {
        name: "Array.includes miss",
        prep: "globalThis.a = new Array(@N).fill(1); 0",
        op: "a.includes(2)",
        sizes: &[3_000_000],
    },
    NativeOp {
        name: "BigInt multiply (bits)",
        prep: "globalThis.a = (1n << BigInt(@N)) - 1n; 0",
        op: "String((a * a) & 1n)",
        sizes: &[
            1 << 17,
            1 << 18,
            1 << 19,
            1 << 20,
            1 << 21,
            1 << 22,
            1 << 23,
        ],
    },
    NativeOp {
        name: "BigInt power (exponent)",
        prep: "0",
        op: "String((3n ** BigInt(@N)) & 1n)",
        sizes: &[
            1 << 16,
            1 << 17,
            1 << 18,
            1 << 19,
            1 << 20,
            1 << 21,
            1 << 22,
        ],
    },
    NativeOp {
        name: "BigInt to string (bits)",
        prep: "globalThis.a = (1n << BigInt(@N)) - 1n; 0",
        op: "a.toString().length",
        sizes: &[
            1 << 15,
            1 << 16,
            1 << 17,
            1 << 18,
            1 << 19,
            1 << 20,
            1 << 21,
        ],
    },
    NativeOp {
        name: "BigInt from string (digits)",
        prep: "globalThis.s = '9'.repeat(@N); 0",
        op: "String(BigInt(s) & 1n)",
        sizes: &[
            1 << 14,
            1 << 15,
            1 << 16,
            1 << 17,
            1 << 18,
            1 << 19,
            1 << 20,
        ],
    },
    NativeOp {
        name: "Float64Array.sort",
        prep: "globalThis.t = new Float64Array(@N); let x = 1; for (let i = 0; i < @N; i++) { x = (x * 1103515245 + 12345) % 2147483648; t[i] = x; } 0",
        op: "t.sort().length",
        sizes: &[1_000_000, 4_000_000, 7_000_000],
    },
    NativeOp {
        name: "Array.sort, default order",
        prep: "globalThis.a = []; let x = 1; for (let i = 0; i < @N; i++) { x = (x * 1103515245 + 12345) % 2147483648; a.push(x); } 0",
        op: "a.sort().length",
        sizes: &[200_000, 800_000],
    },
    NativeOp {
        name: "JSON.stringify",
        prep: "globalThis.o = []; for (let i = 0; i < @N; i++) o.push({ a: i, b: 'x' + i }); 0",
        op: "JSON.stringify(o).length",
        sizes: &[100_000, 250_000],
    },
    NativeOp {
        name: "JSON.parse",
        prep: "globalThis.j = '[' + '1,'.repeat(@N) + '1]'; 0",
        op: "JSON.parse(j).length",
        sizes: &[500_000, 2_000_000],
    },
    NativeOp {
        name: "Array.join",
        prep: "globalThis.a = new Array(@N).fill(12345); 0",
        op: "a.join(',').length",
        sizes: &[1_000_000, 3_000_000],
    },
    NativeOp {
        name: "String.replaceAll",
        prep: "globalThis.s = 'ab'.repeat(@N); 0",
        op: "s.replaceAll('a', 'c').length",
        sizes: &[2_000_000, 8_000_000],
    },
    NativeOp {
        name: "regex global replace",
        prep: "globalThis.s = 'ab'.repeat(@N); 0",
        op: "s.replace(/a/g, 'c').length",
        sizes: &[1_000_000, 4_000_000],
    },
    NativeOp {
        name: "String.normalize",
        prep: "globalThis.s = '\\u00e9'.repeat(@N); 0",
        op: "s.normalize('NFD').length",
        sizes: &[1_000_000, 4_000_000],
    },
    NativeOp {
        name: "Atomics.wait, 3 s",
        prep: "globalThis.ia = new Int32Array(new SharedArrayBuffer(4)); 0",
        op: "Atomics.wait(ia, 0, 0, 3000)",
        sizes: &[1],
    },
];

/// Which built-ins honour the interrupt, and how long one call of the others
/// can run inside the 64 MB limit.
pub fn native_ops(report: &mut Report) {
    let deadline = Duration::from_millis(100);
    let mut worst = (Duration::ZERO, "");
    for op in NATIVE_OPS {
        let mut rows: Vec<String> = Vec::new();
        for &size in op.sizes {
            let engine = Engine::new(64 << 20, None);
            let prep = op.prep.replace("@N", &size.to_string());
            let code = op.op.replace("@N", &size.to_string());
            let label = if op.sizes.len() > 1 {
                format!("{size}: ")
            } else {
                String::new()
            };
            if let Err(error) = engine.eval(&prep) {
                rows.push(format!("{label}input not built ({})", short(&error)));
                break;
            }
            engine.arm(deadline);
            let started = Instant::now();
            let result = engine.eval(&code);
            let took = started.elapsed();
            engine.disarm();
            let ms = took.as_secs_f64() * 1000.0;
            let interrupted = matches!(&result, Err(e) if e.contains("interrupted"));
            if interrupted && took < deadline + Duration::from_millis(150) {
                rows.push(format!("{label}interrupted at {ms:.0} ms"));
                break;
            }
            match &result {
                Ok(_) => rows.push(format!("{label}{ms:.0} ms, ran to the end")),
                Err(_) if interrupted => {
                    rows.push(format!("{label}{ms:.0} ms, interrupted only afterwards"))
                }
                Err(error) => {
                    rows.push(format!("{label}{ms:.0} ms then {}", short(error)));
                }
            }
            if (result.is_ok() || interrupted) && took > worst.0 {
                worst = (took, op.name);
            }
            if took > Duration::from_millis(2500) || (result.is_err() && !interrupted) {
                break;
            }
        }
        report.fact(op.name, rows.join("; "));
    }
    report.fact("interrupt deadline in this test", "100 ms");
    report.fact(
        "longest single call that ignored the interrupt",
        format!("{:.0} ms ({})", worst.0.as_secs_f64() * 1000.0, worst.1),
    );
}

/// The interrupt handler is asked once per 10000 branches and calls, not once
/// per some time. A loop whose body is a slow built-in gets far past the
/// limit before the handler is asked again.
pub fn interrupt_granularity(report: &mut Report) {
    let deadline = Duration::from_millis(100);
    report.fact("interrupt deadline in this test", "100 ms");
    let cases: [(&str, String); 4] = [
        ("empty loop body", "for (;;) { n++; }".to_owned()),
        ("JSON.stringify of 100 objects", stringify_loop(100)),
        ("JSON.stringify of 1000 objects", stringify_loop(1000)),
        ("JSON.stringify of 10000 objects", stringify_loop(10_000)),
    ];
    let mut slowest = Duration::ZERO;
    let mut plain = Duration::MAX;
    for (index, (name, code)) in cases.into_iter().enumerate() {
        let engine = Engine::new(64 << 20, None);
        engine.eval("globalThis.n = 0; 0").expect("prep");
        engine.arm(deadline);
        let started = Instant::now();
        let result = engine.eval(&code);
        let took = started.elapsed();
        engine.disarm();
        let rounds: f64 = engine
            .eval("n")
            .ok()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0.0);
        let per_round = took.as_secs_f64() * 1000.0 / rounds.max(1.0);
        slowest = slowest.max(took);
        if index == 0 {
            plain = took;
        }
        report.fact(
            format!("loop: {name}"),
            format!(
                "stopped at {:.0} ms after {rounds:.0} rounds ({per_round:.4} ms each); {}",
                took.as_secs_f64() * 1000.0,
                match &result {
                    Err(e) if e.contains("interrupted") => "interrupted".to_owned(),
                    other => show(other),
                }
            ),
        );
    }
    report.fact(
        "worst overrun of the 100 ms deadline",
        format!("{:.0} ms", slowest.as_secs_f64() * 1000.0),
    );
    report.check(
        "a loop of plain JS is stopped within 50 ms of the deadline",
        plain < deadline + Duration::from_millis(50),
    );
}

/// CPU time this thread has used so far, as the scheduler counts it. Wall
/// time is useless for a small difference when other work shares the machine.
fn thread_cpu() -> Option<Duration> {
    let text = std::fs::read_to_string("/proc/thread-self/schedstat").ok()?;
    let ns: u64 = text.split_whitespace().next()?.parse().ok()?;
    (ns > 0).then(|| Duration::from_nanos(ns))
}

/// What the interrupt handler costs. QuickJS asks it once per
/// JS_INTERRUPT_COUNTER_INIT branches and calls (10000 as shipped), so the
/// cost matters only when that number is made smaller.
///
/// The machine may be busy, so this compares many short runs in pairs (one
/// without a handler, one with) and reports the middle ratio.
pub fn handler_cost(report: &mut Report) {
    const ROUNDS: u64 = 5_000_000;
    const PAIRS: usize = 60;
    // In a function: a second eval may not declare the same global `let`.
    let code = format!(
        "(() => {{ let s = 0; for (let i = 0; i < {ROUNDS}; i++) {{ s += i; }} return s; }})()"
    );
    let rt = Runtime::new().expect("runtime");
    let ctx = Context::full(&rt).expect("context");
    let cpu_clock = thread_cpu().is_some();
    let run = || {
        let wall = Instant::now();
        let cpu = thread_cpu();
        let sum: f64 = ctx.with(|ctx| ctx.eval(code.as_str()).expect("loop"));
        assert!(sum > 0.0);
        match (cpu, thread_cpu()) {
            (Some(before), Some(after)) => after - before,
            _ => wall.elapsed(),
        }
    };

    // Same work as the harness's handler: two flags and the clock.
    let calls = Rc::new(Cell::new(0u64));
    let flags = Rc::new((
        std::sync::atomic::AtomicBool::new(false),
        std::sync::atomic::AtomicBool::new(false),
    ));
    let since = Instant::now();
    let install = || {
        let calls = calls.clone();
        let flags = flags.clone();
        rt.set_interrupt_handler(Some(Box::new(move || {
            calls.set(calls.get() + 1);
            flags.0.load(std::sync::atomic::Ordering::Relaxed)
                || flags.1.load(std::sync::atomic::Ordering::Relaxed)
                || since.elapsed() > Duration::from_secs(3600)
        })));
    };

    // The handler's own cost, called straight from Rust.
    let direct = {
        let mut handler = {
            let flags = flags.clone();
            move || {
                flags.0.load(std::sync::atomic::Ordering::Relaxed)
                    || flags.1.load(std::sync::atomic::Ordering::Relaxed)
                    || since.elapsed() > Duration::from_secs(3600)
            }
        };
        let started = Instant::now();
        let mut fired = 0u32;
        for _ in 0..2_000_000 {
            fired += std::hint::black_box(&mut handler)() as u32;
        }
        assert_eq!(fired, 0);
        started.elapsed().as_secs_f64() * 1e9 / 2_000_000.0
    };

    let mut ratios = Vec::with_capacity(PAIRS);
    let mut bare_best = Duration::MAX;
    let mut with_best = Duration::MAX;
    for pair in 0..PAIRS {
        // Alternate which one goes first, so a drift does not favour one.
        let (bare, with) = if pair % 2 == 0 {
            rt.set_interrupt_handler(None);
            let bare = run();
            install();
            (bare, run())
        } else {
            install();
            let with = run();
            rt.set_interrupt_handler(None);
            (run(), with)
        };
        bare_best = bare_best.min(bare);
        with_best = with_best.min(with);
        ratios.push(with.as_secs_f64() / bare.as_secs_f64());
    }
    rt.set_interrupt_handler(None);
    ratios.sort_by(|a, b| a.total_cmp(b));
    let percent = |ratio: f64| (ratio - 1.0) * 100.0;
    let per_run = calls.get() / PAIRS as u64;

    report.fact(
        "clock used",
        if cpu_clock {
            "CPU time of this thread"
        } else {
            "wall time (no schedstat)"
        },
    );
    report.fact(
        format!("{ROUNDS} rounds of an empty loop, best of {PAIRS}"),
        format!(
            "{:.1} ms without a handler, {:.1} ms with one",
            bare_best.as_secs_f64() * 1000.0,
            with_best.as_secs_f64() * 1000.0
        ),
    );
    report.fact(
        format!("cost of the handler, middle of {PAIRS} paired runs"),
        format!(
            "{:+.1} % (quarter points {:+.1} % and {:+.1} %)",
            percent(ratios[PAIRS / 2]),
            percent(ratios[PAIRS / 4]),
            percent(ratios[PAIRS * 3 / 4])
        ),
    );
    report.fact(
        "the handler was asked",
        format!(
            "{per_run} times a run: once per {:.0} rounds",
            ROUNDS as f64 / per_run.max(1) as f64
        ),
    );
    report.fact(
        "one handler call, straight from Rust",
        format!(
            "{direct:.0} ns; one loop round {:.1} ns",
            bare_best.as_secs_f64() * 1e9 / ROUNDS as f64
        ),
    );
}

fn stringify_loop(objects: u32) -> String {
    format!(
        "globalThis.o = []; for (let i = 0; i < {objects}; i++) o.push({{ a: i, b: 'x' + i }}); \
         for (;;) {{ JSON.stringify(o); n++; }}"
    )
}

/// What running out of memory looks like from JS and from Rust.
pub fn oom(report: &mut Report) {
    let limit = 64 << 20;
    let fresh = |code: &str| {
        let engine = Engine::new(limit, None);
        let result = engine.eval(code);
        let used = engine.rt.memory_usage().malloc_size as f64 / (1 << 20) as f64;
        (result, used)
    };

    // The refused allocation is big: there is room left for the error object.
    let (big, _) = fresh(
        r#"let n = 0, r = "not caught"; let a = [];
           try { for (;;) { a.push(new Array(1000).fill(0)); n++; } }
           catch (e) { a = null; r = "caught after " + n + " arrays: " + (e === null ? "null" : String(e)); }
           r"#,
    );
    report.fact(
        "arrays of 1000 until it fails, inside try/catch",
        show(&big),
    );

    // The refused allocation is tiny: nothing is left, not even for the error.
    let (tiny, _) = fresh(
        r#"let head = null, n = 0, r = "not caught";
           try { for (;;) { head = { next: head }; n++; } }
           catch (e) { head = null; r = "caught after " + n + " objects: " + (e === null ? "null" : String(e)); }
           r"#,
    );
    report.fact("tiny objects until it fails, inside try/catch", show(&tiny));
    report.fact(
        "so try/catch sees OOM",
        format!(
            "big refusal: {}, tiny refusal: {}",
            if big.is_ok() {
                "yes"
            } else {
                "no, the error passes through"
            },
            if tiny.is_ok() {
                "yes, as the value null"
            } else {
                "no, the error passes through"
            },
        ),
    );

    for (name, code) in [
        (
            "new InternalError() thrown by JS itself",
            r#"let r = "not caught"; try { throw new InternalError("mine"); } catch (e) { r = "caught " + e; } r"#,
        ),
        (
            "string doubling",
            r#"let s = "x", r = "not caught"; try { for (;;) s += s; } catch (e) { r = "caught " + e; } r"#,
        ),
        (
            "stack overflow",
            r#"let r = "not caught"; function f() { f(); } try { f(); } catch (e) { r = "caught " + e.name; } r"#,
        ),
        (
            "new ArrayBuffer(128 MB)",
            r#"let r = "not caught"; try { new ArrayBuffer(128 << 20); r = "allocated"; } catch (e) { r = "caught " + e; } r"#,
        ),
        (
            "'x'.repeat(100e6)",
            r#"let r = "not caught"; try { 'x'.repeat(100e6); r = "allocated"; } catch (e) { r = "caught " + e; } r"#,
        ),
    ] {
        report.fact(format!("{name}, inside try/catch"), show(&fresh(code).0));
    }

    // Garbage that only the cycle collector can free, beside live data.
    for live in [30, 45] {
        let (result, used) = fresh(&format!(
            r#"globalThis.live = new Uint8Array({live} << 20); let i = 0;
               for (; i < 2e6; i++) {{ const a = {{ pad: new Array(100).fill(0) }}; a.self = a; }}
               "ran all " + i + " rounds""#
        ));
        report.fact(
            format!("{live} MB live, plus 2e6 rounds of cyclic garbage"),
            format!("{}; heap afterwards {used:.0} MB", show(&result)),
        );
        if live == 30 {
            report.check(
                "cyclic garbage is collected when the heap is half full",
                result.is_ok(),
            );
        }
    }

    // A limit too small to even build a context.
    let rt = Runtime::new().expect("runtime");
    rt.set_memory_limit(64 << 10);
    let tiny_context = Context::full(&rt);
    report.fact(
        "Context::full under a 64 KB limit",
        match &tiny_context {
            Ok(_) => "created".to_owned(),
            Err(error) => format!("Err({error})"),
        },
    );
    drop(tiny_context);
    drop(rt);

    report.fact(
        "peak RSS of this process",
        format!("{:.0} MB", peak_rss_mb()),
    );
    report.check(
        "peak RSS stays near the 64 MB limit",
        peak_rss_mb() < 64.0 + 40.0,
    );
}

/// Deep recursion written in JS, and built-ins that recurse natively. In the
/// two `bind` tests the name is reset each round, because `bind` makes it
/// "bound " + the old name and a long chain would run out of memory first.
pub const STACK_TESTS: &[(&str, &str)] = &[
    (
        "recursion",
        "let d = 0; function f() { d++; f(); } try { f(); r = 'no error'; } catch (e) { r = e.name + ' at depth ' + d; } r",
    ),
    (
        "async_recursion",
        "let d = 0; async function f() { d++; await f(); } f().catch(() => {}); try { r = 'returned at depth ' + d; } catch (e) { r = String(e); } r",
    ),
    (
        "json_parse_deep",
        "try { JSON.parse('['.repeat(200000) + ']'.repeat(200000)); r = 'ok'; } catch (e) { r = e.name + ': ' + e.message; } r",
    ),
    (
        "json_stringify_deep",
        "let a = []; for (let i = 0; i < 200000; i++) a = [a]; try { JSON.stringify(a); r = 'ok'; } catch (e) { r = e.name + ': ' + e.message; } a = null; r",
    ),
    (
        "free_deep_structure",
        "let a = []; for (let i = 0; i < 300000; i++) a = [a]; a = null; 'freed 300000 nested arrays'",
    ),
    (
        "regex_deep_groups",
        "try { new RegExp('('.repeat(100000) + 'a' + ')'.repeat(100000)).test('a'); r = 'ok'; } catch (e) { r = e.name + ': ' + e.message; } r",
    ),
    (
        "eval_deep_parens",
        "try { eval('('.repeat(100000) + '1' + ')'.repeat(100000)); r = 'ok'; } catch (e) { r = e.name + ': ' + e.message; } r",
    ),
    (
        "eval_deep_array_literal",
        "try { eval('['.repeat(100000) + ']'.repeat(100000)); r = 'ok'; } catch (e) { r = e.name + ': ' + e.message; } r",
    ),
    (
        "bind_chain",
        "let f = () => 1; for (let i = 0; i < 100000; i++) { f = f.bind(null); Object.defineProperty(f, 'name', { value: 0 }); } try { f(); r = 'ok'; } catch (e) { r = e.name + ': ' + e.message; } r",
    ),
    (
        "proxy_chain_get",
        "let p = {}; for (let i = 0; i < 200000; i++) p = new Proxy(p, {}); try { p.x; r = 'ok'; } catch (e) { r = e.name + ': ' + e.message; } r",
    ),
    (
        "proxy_chain_keys",
        "let p = {}; for (let i = 0; i < 200000; i++) p = new Proxy(p, {}); try { Object.keys(p); r = 'ok'; } catch (e) { r = e.name + ': ' + e.message; } r",
    ),
    (
        "nested_array_to_string",
        "let a = []; for (let i = 0; i < 200000; i++) a = [a]; try { String(a); r = 'ok'; } catch (e) { r = e.name + ': ' + e.message; } r",
    ),
    (
        "flat_deep",
        "let a = []; for (let i = 0; i < 200000; i++) a = [a]; try { a.flat(Infinity); r = 'ok'; } catch (e) { r = e.name + ': ' + e.message; } r",
    ),
    (
        "getter_recursion",
        "const o = { get x() { return this.x; } }; try { o.x; r = 'ok'; } catch (e) { r = e.name + ': ' + e.message; } r",
    ),
    (
        "to_primitive_recursion",
        "const o = { [Symbol.toPrimitive]() { return `${o}`; } }; try { `${o}`; r = 'ok'; } catch (e) { r = e.name + ': ' + e.message; } r",
    ),
    (
        "yield_star_deep",
        "function* g(n) { if (n > 0) yield* g(n - 1); else yield 1; } try { r = 'ok ' + [...g(100000)].length; } catch (e) { r = e.name + ': ' + e.message; } r",
    ),
    (
        "instanceof_bound_chain",
        "let C = function () {}; for (let i = 0; i < 100000; i++) { C = C.bind(null); Object.defineProperty(C, 'name', { value: 0 }); } try { ({}) instanceof C; r = 'ok'; } catch (e) { r = e.name + ': ' + e.message; } r",
    ),
    (
        "nested_template_parse",
        "try { eval('`${'.repeat(20000) + '1' + '}`'.repeat(20000)); r = 'ok'; } catch (e) { r = e.name + ': ' + e.message; } r",
    ),
    (
        "string_concat_both_ends",
        "let s = 'x'; for (let i = 0; i < 20000; i++) s = 'a' + s + 'b'; 'ok ' + s.length + ' ' + s.charCodeAt(10000)",
    ),
];

/// Runs one stack test on a thread with the given stack sizes and prints the
/// result. A crash here takes the (child) process down, which is the point.
pub fn stack_test(thread_stack: Option<usize>, js_stack: Option<usize>, test: &str) -> String {
    let code = STACK_TESTS
        .iter()
        .find(|(name, _)| *name == test)
        .map(|(_, code)| *code)
        .unwrap_or_else(|| panic!("unknown stack test {test}"));
    let mut builder = std::thread::Builder::new().name("js-plugin".into());
    if let Some(size) = thread_stack {
        builder = builder.stack_size(size);
    }
    let handle = builder
        .spawn(move || {
            let engine = Engine::new(64 << 20, js_stack);
            // Scripts run in strict mode, so the result variable is declared here.
            let result = engine.eval(&format!("let r; {code}"));
            let _ = engine.drain();
            show(&result)
        })
        .expect("spawn");
    match handle.join() {
        Ok(result) => result,
        Err(_) => "the thread panicked".to_owned(),
    }
}

/// Drops the runtime while Rust still holds a JS value from it.
pub fn leak_persistent(report: &mut Report) {
    let rt = Runtime::new().expect("runtime");
    let ctx = Context::full(&rt).expect("context");
    let kept: Persistent<Function<'static>> = ctx.with(|ctx| {
        let f: Function = ctx.eval("(function () { return 1; })").expect("eval");
        Persistent::save(&ctx, f)
    });
    println!("NOTE dropping the runtime while a Persistent is still alive");
    drop(ctx);
    drop(rt);
    // Reached only when the engine did not abort the process.
    report.fact(
        "runtime dropped with a live Persistent",
        "the process survived",
    );
    std::mem::forget(kept);
}

/// The same mistake, hidden: a host function's state keeps a JS function.
/// JS owns the Rust closure, the closure owns the state, the state owns JS.
pub fn leak_cycle(report: &mut Report) {
    use std::{cell::RefCell, rc::Rc};
    let rt = Runtime::new().expect("runtime");
    let ctx = Context::full(&rt).expect("context");
    let state: Rc<RefCell<Option<Persistent<Function<'static>>>>> = Rc::default();
    ctx.with(|ctx| {
        let state = state.clone();
        let keep = Function::new(ctx.clone(), move |f: Persistent<Function<'static>>| {
            *state.borrow_mut() = Some(f);
        })
        .expect("function");
        ctx.globals().set("keep", keep).expect("set");
        ctx.eval::<(), _>("keep(function handler() {})")
            .expect("eval");
    });
    drop(state);
    println!("NOTE dropping the runtime while a host function's state holds a JS function");
    drop(ctx);
    drop(rt);
    report.fact(
        "runtime dropped while a host function's state holds a JS function",
        "the process survived",
    );
}

/// The fix for both: empty the Rust state first.
pub fn leak_avoided(report: &mut Report) {
    use std::{cell::RefCell, rc::Rc};
    let rt = Runtime::new().expect("runtime");
    let ctx = Context::full(&rt).expect("context");
    let state: Rc<RefCell<Option<Persistent<Function<'static>>>>> = Rc::default();
    ctx.with(|ctx| {
        let state = state.clone();
        let keep = Function::new(ctx.clone(), move |f: Persistent<Function<'static>>| {
            *state.borrow_mut() = Some(f);
        })
        .expect("function");
        ctx.globals().set("keep", keep).expect("set");
        ctx.eval::<(), _>("keep(function handler() {})")
            .expect("eval");
    });
    state.borrow_mut().take();
    drop(ctx);
    drop(rt);
    report.fact(
        "same, but the state is emptied before the drop",
        "the process survived",
    );
    report.check("emptying the Rust state first avoids the abort", true);
}

/// A Rust function called from JS panics.
pub fn panic_in_host_fn(report: &mut Report) {
    let handle = std::thread::Builder::new()
        .name("js-plugin".into())
        .spawn(|| {
            let engine = Engine::new(64 << 20, None);
            engine.ctx.with(|ctx| {
                let boom =
                    Function::new(ctx.clone(), || -> i32 { panic!("bug in a host function") })
                        .expect("function");
                ctx.globals().set("boom", boom).expect("set");
            });
            let result = engine.eval(
                "let r; try { boom(); r = 'no throw'; } catch (e) { r = 'JS caught: ' + e; } r",
            );
            let after = engine.eval("'runtime still works: ' + (1 + 1)");
            (show(&result), show(&after))
        })
        .expect("spawn");
    match handle.join() {
        Ok((result, after)) => {
            report.fact("host function panics, called inside try/catch", result);
            report.fact("  afterwards", after);
            report.fact("plugin thread", "survived");
        }
        Err(payload) => {
            let message = payload
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "?".to_owned());
            report.fact(
                "host function panics, called inside try/catch",
                format!("the panic came out of the thread: {message}"),
            );
            report.fact("plugin thread", "ended by the panic; the process survived");
        }
    }
}
