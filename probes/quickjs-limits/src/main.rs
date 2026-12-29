//! Probe: do the JS plugin limits in plans/plugins.md hold with rquickjs?
//!
//! Without arguments it runs every scenario, each in its own child process,
//! so a crash is a result and not the end of the run. `run <name>` runs one
//! scenario in this process.
//!
//!     cargo run --release
//!     cargo run --release -- run cpu_loop
//!
//! QuickJS asks the interrupt handler once per JS_INTERRUPT_COUNTER_INIT
//! branches and calls: a constant in quickjs.c, 10000 as shipped. To try
//! another value, copy the rquickjs-sys crate, change that line, and build
//! with `[patch.crates-io] rquickjs-sys = { path = "..." }`. The scenarios
//! that show the difference are engine_interrupt_granularity,
//! engine_handler_cost and teardown_native.

mod async_variant;
mod engine;
mod harness;
mod scenarios;

use std::{
    io::Read,
    os::unix::process::ExitStatusExt,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// What a scenario found, and whether the spec's expectations held.
#[derive(Default)]
pub struct Report {
    facts: Vec<(String, String)>,
    checks: Vec<(String, bool)>,
}

impl Report {
    pub fn fact(&mut self, key: impl ToString, value: impl ToString) {
        self.facts.push((key.to_string(), value.to_string()));
    }

    pub fn check(&mut self, what: impl ToString, held: bool) {
        self.checks.push((what.to_string(), held));
    }

    pub fn merge(&mut self, other: Report) {
        self.facts.extend(other.facts);
        self.checks.extend(other.checks);
    }

    fn print(&self) {
        for (key, value) in &self.facts {
            println!("FACT {key}: {value}");
        }
        for (what, held) in &self.checks {
            println!("CHECK {} {what}", if *held { "pass" } else { "FAIL" });
        }
    }
}

/// Scenario name, what it asks, and a time limit for the child process.
const SCENARIOS: &[(&str, &str, u64)] = &[
    ("cpu_loop", "CPU limit: a synchronous infinite loop", 30),
    (
        "cpu_guarded",
        "CPU limit: the loop sits in try/catch/finally",
        30,
    ),
    (
        "cpu_microtasks",
        "CPU limit: an endless chain of microtasks",
        30,
    ),
    (
        "cpu_promise_ctor",
        "CPU limit: the loop sits in a Promise executor",
        30,
    ),
    (
        "cpu_top_level",
        "CPU limit: the module loops while loading",
        30,
    ),
    (
        "cpu_many_short_turns",
        "CPU limit: much work in short turns is allowed",
        30,
    ),
    (
        "engine_uncatchable",
        "Engine: can JS catch an interrupt and go on?",
        30,
    ),
    (
        "engine_native_ops",
        "Engine: which built-ins honour the interrupt?",
        300,
    ),
    (
        "engine_interrupt_granularity",
        "Engine: how late can an interrupt land?",
        300,
    ),
    (
        "engine_handler_cost",
        "Engine: what the interrupt handler costs",
        60,
    ),
    (
        "cpu_one_long_builtin",
        "CPU limit: one built-in call runs past the limit",
        60,
    ),
    (
        "teardown_native",
        "CPU limit and abort: a loop of slow built-ins",
        180,
    ),
    (
        "mem_engine_limit",
        "Memory limit: JS_SetMemoryLimit alone",
        60,
    ),
    (
        "mem_flagging",
        "Memory limit: allocator that tells the host",
        60,
    ),
    (
        "mem_returned",
        "Memory limit: memory comes back after an abort",
        60,
    ),
    (
        "engine_oom",
        "Engine: what running out of memory looks like",
        60,
    ),
    (
        "await_never",
        "Await limit: a Promise that never settles",
        60,
    ),
    (
        "await_apply_never",
        "Await limit: apply or the module never finishes",
        30,
    ),
    (
        "await_tool_pause",
        "Await limit: waiting for a tool call is not counted",
        30,
    ),
    (
        "teardown_idle",
        "Abort an idle plugin with work pending",
        30,
    ),
    ("teardown_busy", "Abort a plugin that is in a JS loop", 30),
    ("isolation", "A looping plugin does not slow the others", 60),
    ("cycles", "600 plugins started and aborted in a row", 300),
    ("engine_panic", "A Rust function called from JS panics", 30),
    (
        "engine_leak",
        "The runtime is dropped while Rust holds a JS value",
        30,
    ),
    (
        "engine_leak_cycle",
        "Same, with the JS value held by a host function's state",
        30,
    ),
    (
        "engine_leak_avoided",
        "Same, with the state emptied first",
        30,
    ),
    (
        "async_runtime",
        "Same limits with rquickjs AsyncRuntime",
        60,
    ),
];

/// Thread stack and QuickJS stack limit, in KiB. 0 means "leave the default".
const STACK_CONFIGS: &[(&str, usize, usize, bool)] = &[
    ("thread 8 MiB, QuickJS limit 1 MiB", 8 << 10, 1 << 10, true),
    ("thread default (2 MiB), QuickJS default", 0, 0, true),
    ("thread 1 MiB, QuickJS limit 1 MiB", 1 << 10, 1 << 10, false),
    (
        "thread 2 MiB, QuickJS limit switched off",
        2 << 10,
        usize::MAX,
        false,
    ),
];

fn run_scenario(name: &str) -> Report {
    let mut report = Report::default();
    let tokio = || {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_time()
            .build()
            .expect("tokio")
    };
    match name {
        "cpu_loop" => tokio().block_on(scenarios::cpu_loop(&mut report)),
        "cpu_guarded" => tokio().block_on(scenarios::cpu_guarded(&mut report)),
        "cpu_microtasks" => tokio().block_on(scenarios::cpu_microtasks(&mut report)),
        "cpu_promise_ctor" => tokio().block_on(scenarios::cpu_promise_ctor(&mut report)),
        "cpu_top_level" => tokio().block_on(scenarios::cpu_top_level(&mut report)),
        "cpu_many_short_turns" => tokio().block_on(scenarios::cpu_many_short_turns(&mut report)),
        "await_never" => tokio().block_on(scenarios::await_never(&mut report)),
        "await_apply_never" => tokio().block_on(scenarios::await_apply_never(&mut report)),
        "await_tool_pause" => tokio().block_on(scenarios::await_tool_pause(&mut report)),
        "mem_engine_limit" => tokio().block_on(scenarios::mem_engine_limit(&mut report)),
        "mem_flagging" => tokio().block_on(scenarios::mem_flagging(&mut report)),
        "mem_returned" => tokio().block_on(scenarios::mem_returned(&mut report)),
        "teardown_idle" => tokio().block_on(scenarios::teardown_idle(&mut report)),
        "teardown_busy" => tokio().block_on(scenarios::teardown_busy(&mut report)),
        "teardown_native" => tokio().block_on(scenarios::teardown_native(&mut report)),
        "cpu_one_long_builtin" => tokio().block_on(scenarios::cpu_one_long_builtin(&mut report)),
        "isolation" => tokio().block_on(scenarios::isolation(&mut report)),
        "cycles" => tokio().block_on(scenarios::cycles(&mut report)),
        "engine_uncatchable" => engine::uncatchable(&mut report),
        "engine_native_ops" => engine::native_ops(&mut report),
        "engine_interrupt_granularity" => engine::interrupt_granularity(&mut report),
        "engine_handler_cost" => engine::handler_cost(&mut report),
        "engine_oom" => engine::oom(&mut report),
        "engine_panic" => engine::panic_in_host_fn(&mut report),
        "engine_leak" => engine::leak_persistent(&mut report),
        "engine_leak_cycle" => engine::leak_cycle(&mut report),
        "engine_leak_avoided" => engine::leak_avoided(&mut report),
        "async_runtime" => async_variant::run(&mut report),
        other => panic!("unknown scenario {other}"),
    }
    report
}

struct ChildResult {
    status: String,
    clean_exit: bool,
    stdout: String,
    stderr: String,
    took: Duration,
}

fn run_child(args: &[&str], limit: Duration) -> ChildResult {
    let exe = std::env::current_exe().expect("current exe");
    let started = Instant::now();
    let mut child = Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn child");
    let mut out = child.stdout.take().expect("stdout");
    let mut err = child.stderr.take().expect("stderr");
    let out_reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = out.read_to_string(&mut text);
        text
    });
    let err_reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = err.read_to_string(&mut text);
        text
    });
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait") {
            break status;
        }
        if started.elapsed() > limit {
            timed_out = true;
            let _ = child.kill();
            break child.wait().expect("wait");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let describe = if timed_out {
        format!("killed after {} s without finishing", limit.as_secs())
    } else if let Some(signal) = status.signal() {
        let name = match signal {
            6 => "SIGABRT",
            11 => "SIGSEGV",
            7 => "SIGBUS",
            _ => "signal",
        };
        format!("the process died: {name} ({signal})")
    } else {
        format!("exit code {}", status.code().unwrap_or(-1))
    };
    ChildResult {
        status: describe,
        clean_exit: !timed_out && status.success(),
        stdout: out_reader.join().unwrap_or_default(),
        stderr: err_reader.join().unwrap_or_default(),
        took: started.elapsed(),
    }
}

fn run_all(filter: Option<&str>) {
    let mut failed: Vec<String> = Vec::new();
    let mut total_checks = 0;
    println!("rquickjs 0.15.0, QuickJS-NG {}", engine_version());
    println!(
        "build: {}",
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        }
    );

    for (name, title, limit) in SCENARIOS {
        if filter.is_some_and(|f| !name.contains(f)) {
            continue;
        }
        let child = run_child(&["run", name], Duration::from_secs(*limit));
        println!("\n## {name}: {title}");
        let mut any_check = false;
        for line in child.stdout.lines() {
            if let Some(fact) = line.strip_prefix("FACT ") {
                println!("  {fact}");
            } else if let Some(check) = line.strip_prefix("CHECK ") {
                any_check = true;
                total_checks += 1;
                let (verdict, what) = check.split_once(' ').unwrap_or((check, ""));
                println!("  [{verdict}] {what}");
                if verdict != "pass" {
                    failed.push(format!("{name}: {what}"));
                }
            } else if let Some(note) = line.strip_prefix("NOTE ") {
                println!("  ({note})");
            }
        }
        if !child.clean_exit {
            println!("  !! {}", child.status);
            for line in child
                .stderr
                .lines()
                .filter(|l| !l.trim().is_empty())
                .take(4)
            {
                println!("  stderr: {}", line.trim());
            }
            // These two ask what happens; a dead process is their answer.
            if !matches!(*name, "engine_leak" | "engine_leak_cycle") {
                failed.push(format!("{name}: {}", child.status));
            }
        } else if !any_check && child.stdout.trim().is_empty() {
            failed.push(format!("{name}: printed nothing"));
        }
        println!("  ({:.1} s)", child.took.as_secs_f64());
    }

    if filter.is_none_or(|f| "stack".contains(f) || f.contains("stack")) {
        println!("\n## stack: deep recursion and deep built-ins, each in its own process");
        for (label, thread_kib, js_kib, expect_survival) in STACK_CONFIGS {
            println!("  config: {label}");
            let tests: Vec<&str> = if *expect_survival {
                engine::STACK_TESTS.iter().map(|(name, _)| *name).collect()
            } else {
                vec!["recursion"]
            };
            for test in tests {
                let thread_arg = thread_kib.to_string();
                let js_arg = js_kib.to_string();
                let child = run_child(
                    &["stack", &thread_arg, &js_arg, test],
                    Duration::from_secs(60),
                );
                total_checks += 1;
                let result = child
                    .stdout
                    .lines()
                    .find_map(|line| line.strip_prefix("STACK "))
                    .unwrap_or("")
                    .to_owned();
                if child.clean_exit {
                    println!("    [pass] {test}: {result}");
                    if !*expect_survival {
                        println!("           (a crash was expected with this config)");
                    }
                } else {
                    let verdict = if *expect_survival { "FAIL" } else { "note" };
                    println!("    [{verdict}] {test}: {}", child.status);
                    if *expect_survival {
                        failed.push(format!("stack/{label}/{test}: {}", child.status));
                    }
                }
            }
        }
    }

    println!("\n## summary");
    println!("  checks: {total_checks}, failed: {}", failed.len());
    for line in &failed {
        println!("  FAILED {line}");
    }
    if !failed.is_empty() {
        std::process::exit(1);
    }
}

fn engine_version() -> String {
    let version = unsafe { std::ffi::CStr::from_ptr(rquickjs::qjs::JS_GetVersion()) };
    version.to_string_lossy().into_owned()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        [] => run_all(None),
        ["only", filter] => run_all(Some(filter)),
        // For poking at the engine by hand: 64 MB limit, prints the result.
        ["eval", code] => {
            let engine = engine::Engine::new(64 << 20, None);
            println!("{:?}", engine.eval(code));
            println!("drain: {:?}", engine.drain());
            println!(
                "malloc_size: {:.1} MB",
                engine.rt.memory_usage().malloc_size as f64 / (1 << 20) as f64
            );
        }
        ["run", name] => {
            let report = run_scenario(name);
            report.print();
        }
        ["stack", thread_kib, js_kib, test] => {
            let thread_kib: usize = thread_kib.parse().expect("thread stack in KiB");
            let js_kib: usize = js_kib.parse().expect("QuickJS stack in KiB");
            let thread_stack = (thread_kib != 0).then_some(thread_kib << 10);
            let js_stack = match js_kib {
                0 => None,
                usize::MAX => Some(0),
                kib => Some(kib << 10),
            };
            println!("STACK {}", engine::stack_test(thread_stack, js_stack, test));
        }
        _ => {
            eprintln!(
                "usage: probe-quickjs-limits [only <filter> | run <scenario> | stack <thread KiB> <js KiB> <test>]"
            );
            std::process::exit(2);
        }
    }
}
