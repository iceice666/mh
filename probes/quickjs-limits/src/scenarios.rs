//! End-to-end scenarios: a host on tokio, plugins on their own threads.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use crate::{
    Report,
    harness::{
        CallError, Limits, MemoryCheck, Plugin, R_CPU, R_HOST, R_MEMORY, peak_rss_mb, reason_name,
        rss_mb, thread_count,
    },
};

/// One plugin with everything the scenarios call.
const PLUGIN: &str = r#"
export default async function apply(host) {
  host.register("add1", (x) => x + 1);
  host.register("spin", () => { for (;;) {} });
  host.register("spin_guarded", () => {
    try { for (;;) {} }
    catch (e) { host.log("catch ran: " + e); }
    finally { host.log("finally ran"); }
  });
  host.register("spin_microtasks", async () => { for (;;) { await null; } });
  host.register("spin_promise_ctor", () => {
    const p = new Promise(() => { for (;;) {} });
    host.log("statement after the interrupted executor ran");
    p.catch((e) => host.log("rejection handler ran: " + e));
    return "returned normally";
  });
  host.register("ticks", (n) => new Promise((resolve) => {
    let i = 0;
    const tick = () => {
      const t = Date.now();
      while (Date.now() - t < 60) {}
      if (++i < n) setTimeout(tick, 1); else resolve(i);
    };
    tick();
  }));
  host.register("never", () => new Promise(() => {}));
  host.register("host_sleep", (ms) => host.call("sleep", ms));
  host.register("host_never", () => host.call("never", 0));
  host.register("host_fail", async () => {
    try { await host.call("fail", 0); return "no error"; } catch (e) { return "caught: " + e.message; }
  });
  host.register("tool_then_done", async (ms, cx) => { await cx.call("tool", ms); return "done"; });
  host.register("tool_then_never", async (ms, cx) => { await cx.call("tool", ms); await new Promise(() => {}); });
  host.register("eat", (chunk) => { const keep = []; for (;;) keep.push(new Array(chunk).fill(0)); });
  host.register("eat_caught", (chunk) => {
    const keep = [];
    let caught = 0;
    for (;;) {
      try { keep.push(new Array(chunk).fill(0)); }
      catch (e) { if (++caught >= 200) { keep.length = 0; return "caught it " + caught + " times and went on"; } }
    }
  });
  host.register("hold", (mb) => { globalThis.held = new Uint8Array(mb << 20).fill(1); return held.length >> 20; });
  host.register("throws", () => { throw new Error("boom"); });
  host.register("stringify_loop", (objects) => {
    const o = [];
    for (let i = 0; i < objects; i++) o.push({ a: i, b: "x" + i });
    for (;;) JSON.stringify(o);
  });
  host.register("one_long_sort", (elements) => {
    // Quick to build: a block of pseudo-random numbers, copied to fill the array.
    const t = new Float64Array(elements);
    let x = 1;
    for (let i = 0; i < 65536; i++) { x = (x * 1103515245 + 12345) % 2147483648; t[i] = x; }
    for (let n = 65536; n < elements; n *= 2) t.copyWithin(n, 0, Math.min(n, elements - n));
    t.sort();
    return "sorted " + t.length;
  });
  host.register("set_timers", (n) => { for (let i = 0; i < n; i++) setTimeout(() => {}, 3600000); return n; });
}
"#;

fn ms(duration: Duration) -> String {
    format!("{:.0} ms", duration.as_secs_f64() * 1000.0)
}

fn show(result: &Result<String, CallError>) -> String {
    match result {
        Ok(value) => format!("Ok({value})"),
        Err(error) => format!("Err({error})"),
    }
}

fn aborted_for(result: &Result<String, CallError>, reason: u8) -> bool {
    matches!(result, Err(CallError::Aborted(why)) if why == reason_name(reason))
}

async fn loaded(limits: Limits, check: MemoryCheck) -> Arc<Plugin> {
    let plugin = Plugin::spawn(PLUGIN, limits, check);
    plugin.load().await.expect("the probe plugin loads");
    plugin
}

/// Invokes a function that never returns by itself and reports how the CPU
/// limit dealt with it.
async fn cpu_case(report: &mut Report, func: &str) -> Arc<Plugin> {
    let limits = Limits::probe();
    let plugin = loaded(limits, MemoryCheck::EngineLimit).await;
    let warm = plugin.invoke("add1", "1").await;
    report.check("a normal call works first", warm == Ok("2".into()));

    let started = Instant::now();
    let result = plugin.invoke(func, "0").await;
    let took = started.elapsed();
    let end = plugin.wait_exit(Duration::from_secs(5)).await;
    let after = plugin.invoke("add1", "1").await;

    report.fact("CPU limit", ms(limits.cpu));
    report.fact(format!("invoke {func}"), show(&result));
    report.fact("  returned after", ms(took));
    report.fact(
        "thread ended",
        format!("{} (waited {})", end.exited, ms(end.waited)),
    );
    if let Some(exit) = &end.report {
        report.fact("  exit reason", reason_name(exit.reason));
        report.fact("  dropping context and runtime took", ms(exit.drop_time));
        report.fact(
            "  interrupt handler was asked",
            format!("{} times", exit.polls),
        );
        if !exit.detail.is_empty() {
            report.fact("  detail", exit.detail.lines().next().unwrap_or("").trim());
        }
    }
    report.fact("a call after the abort", show(&after));

    report.check(
        "the call ends as Aborted(cpu-limit)",
        aborted_for(&result, R_CPU),
    );
    report.check(
        "it stops within 150 ms of the limit",
        took >= limits.cpu && took < limits.cpu + Duration::from_millis(150),
    );
    report.check("the thread ends by itself", end.exited);
    report.check(
        "later calls fail fast instead of hanging",
        matches!(after, Err(CallError::Aborted(_))),
    );
    plugin
}

pub async fn cpu_loop(report: &mut Report) {
    cpu_case(report, "spin").await;
}

pub async fn cpu_guarded(report: &mut Report) {
    let plugin = cpu_case(report, "spin_guarded").await;
    let logs = plugin.log_lines();
    report.fact(
        "catch / finally blocks that ran",
        if logs.is_empty() {
            "none".to_owned()
        } else {
            logs.join(" | ")
        },
    );
    report.check("catch and finally do not run", logs.is_empty());
}

pub async fn cpu_microtasks(report: &mut Report) {
    cpu_case(report, "spin_microtasks").await;
}

pub async fn cpu_promise_ctor(report: &mut Report) {
    let plugin = cpu_case(report, "spin_promise_ctor").await;
    let logs = plugin.log_lines();
    let ignored = plugin
        .shared
        .ignored_after_stop
        .load(std::sync::atomic::Ordering::Relaxed);
    report.fact(
        "messages from JS that reached the host after the interrupt",
        if logs.is_empty() {
            "none".to_owned()
        } else {
            logs.join(" | ")
        },
    );
    report.fact(
        "messages JS tried to send after the interrupt, ignored",
        ignored,
    );
    report.check("JS did keep running after the interrupt", ignored > 0);
    report.check(
        "nothing it sent afterwards reached the host",
        logs.is_empty(),
    );
}

pub async fn cpu_top_level(report: &mut Report) {
    let limits = Limits::probe();
    let plugin = Plugin::spawn(
        "for (;;) {}\nexport default function apply() {}\n",
        limits,
        MemoryCheck::EngineLimit,
    );
    let started = Instant::now();
    let result = plugin.load().await;
    let took = started.elapsed();
    let end = plugin.wait_exit(Duration::from_secs(5)).await;
    report.fact("load a module that loops at top level", show(&result));
    report.fact("  returned after", ms(took));
    report.fact("thread ended", end.exited);
    report.check(
        "loading ends as Aborted(cpu-limit)",
        aborted_for(&result, R_CPU),
    );
    report.check("the thread ends by itself", end.exited);
}

/// Much CPU in total, but never one long stretch: must not be aborted.
pub async fn cpu_many_short_turns(report: &mut Report) {
    let limits = Limits {
        await_: Duration::from_secs(5),
        ..Limits::probe()
    };
    let plugin = loaded(limits, MemoryCheck::EngineLimit).await;
    let started = Instant::now();
    let result = plugin.invoke("ticks", "12").await;
    let took = started.elapsed();
    report.fact("12 timer ticks of 60 ms busy work each", show(&result));
    report.fact("  total time", ms(took));
    report.fact("CPU limit", ms(limits.cpu));
    report.check(
        "work split across turns is not counted as one stretch",
        result == Ok("12".into()),
    );
    let end = plugin.abort(Duration::from_secs(2)).await;
    report.check("clean abort afterwards", end.exited);
}

pub async fn await_never(report: &mut Report) {
    let limits = Limits::probe();
    let plugin = loaded(limits, MemoryCheck::EngineLimit).await;

    let started = Instant::now();
    let result = plugin.invoke("never", "0").await;
    let took = started.elapsed();
    let after = plugin.invoke("add1", "41").await;
    report.fact("await limit", ms(limits.await_));
    report.fact(
        "invoke a function whose Promise never settles",
        show(&result),
    );
    report.fact("  returned after", ms(took));
    report.fact("a call right after", show(&after));
    report.check(
        "the call ends as Timeout",
        result == Err(CallError::Timeout),
    );
    report.check(
        "at the limit, not earlier and not much later",
        took >= limits.await_ && took < limits.await_ + Duration::from_millis(100),
    );
    report.check("the plugin keeps working", after == Ok("42".into()));

    let started = Instant::now();
    let result = plugin.invoke("host_never", "0").await;
    report.fact("JS awaits a host call that never answers", show(&result));
    report.fact("  returned after", ms(started.elapsed()));
    report.check(
        "that also ends as Timeout",
        result == Err(CallError::Timeout),
    );

    let rejected = plugin.invoke("host_fail", "0").await;
    report.fact("host call that fails", show(&rejected));
    let thrown = plugin.invoke("throws", "0").await;
    report.fact("function that throws", show(&thrown));
    report.check(
        "errors cross the bridge as errors",
        matches!(&rejected, Ok(text) if text.contains("caught"))
            && matches!(&thrown, Err(CallError::Js(_))),
    );

    // What abandoned calls leave behind in the JS heap.
    for (func, what) in [
        ("never", "a Promise nothing else refers to"),
        ("host_never", "a host call that never answers"),
    ] {
        let before = plugin.memory().await.unwrap_or(0);
        let mut calls = Vec::new();
        for _ in 0..500 {
            let plugin = plugin.clone();
            calls.push(tokio::spawn(async move { plugin.invoke(func, "0").await }));
        }
        let mut timeouts = 0;
        for call in calls {
            if call.await.unwrap() == Err(CallError::Timeout) {
                timeouts += 1;
            }
        }
        let after = plugin.memory().await.unwrap_or(0);
        report.fact(
            format!("500 abandoned calls awaiting {what}"),
            format!(
                "{timeouts} timed out; JS heap {before} -> {after} bytes, {} per call",
                (after - before) / 500
            ),
        );
        report.check(format!("{func}: all 500 time out"), timeouts == 500);
    }

    let end = plugin.abort(Duration::from_secs(2)).await;
    report.fact(
        "abort with 1002 calls pending",
        format!("thread ended: {}", end.exited),
    );
    report.check("clean abort afterwards", end.exited);
}

pub async fn await_apply_never(report: &mut Report) {
    let limits = Limits::probe();
    for (name, source) in [
        (
            "apply returns a Promise that never settles",
            "export default function apply() { return new Promise(() => {}); }\n",
        ),
        (
            "top-level await that never settles",
            "await new Promise(() => {});\nexport default function apply() {}\n",
        ),
    ] {
        let plugin = Plugin::spawn(source, limits, MemoryCheck::EngineLimit);
        let started = Instant::now();
        let result = plugin.load().await;
        let took = started.elapsed();
        let end = plugin.abort(Duration::from_secs(2)).await;
        report.fact(name, format!("{} after {}", show(&result), ms(took)));
        report.fact(
            "  then abort",
            format!("thread ended: {}, waited {}", end.exited, ms(end.waited)),
        );
        report.check(
            format!("{name}: load ends as Timeout"),
            result == Err(CallError::Timeout),
        );
        report.check(format!("{name}: the thread ends on abort"), end.exited);
    }
}

pub async fn await_tool_pause(report: &mut Report) {
    let limits = Limits::probe();
    let plugin = loaded(limits, MemoryCheck::EngineLimit).await;
    let tool = Duration::from_millis(1200);
    report.fact("await limit", ms(limits.await_));
    report.fact("the tool call takes", ms(tool));

    let started = Instant::now();
    let result = plugin.invoke("tool_then_done", "1200").await;
    let took = started.elapsed();
    report.fact(
        "await a tool call, then return",
        format!("{} after {}", show(&result), ms(took)),
    );
    report.check(
        "waiting for a tool call does not use up the await limit",
        result == Ok("\"done\"".into()),
    );

    let started = Instant::now();
    let result = plugin.invoke("tool_then_never", "1200").await;
    let took = started.elapsed();
    report.fact(
        "await a tool call, then a Promise that never settles",
        format!("{} after {}", show(&result), ms(took)),
    );
    report.check(
        "the clock runs again once the tool call is back",
        result == Err(CallError::Timeout)
            && took >= tool + limits.await_
            && took < tool + limits.await_ + Duration::from_millis(150),
    );

    let started = Instant::now();
    let result = plugin.invoke("host_sleep", "1200").await;
    report.fact(
        "a host call that is not a tool call, 1200 ms",
        format!("{} after {}", show(&result), ms(started.elapsed())),
    );
    report.check(
        "only tool calls stop the clock",
        result == Err(CallError::Timeout),
    );
    let end = plugin.abort(Duration::from_secs(2)).await;
    report.check("clean abort afterwards", end.exited);
}

/// Time limits long enough that only the memory limit can end these calls.
fn memory_limits() -> Limits {
    Limits {
        cpu: Duration::from_secs(20),
        await_: Duration::from_secs(20),
        ..Limits::probe()
    }
}

/// Element counts of the arrays the plugin allocates until it fails. The
/// size of the allocation that is refused decides what QuickJS throws.
const CHUNKS: [u32; 4] = [1, 100, 1000, 100_000];

pub async fn mem_engine_limit(report: &mut Report) {
    let limits = memory_limits();
    let base = rss_mb();
    report.fact(
        "memory limit",
        format!("{} MB, JS_SetMemoryLimit only", limits.memory >> 20),
    );

    let mut host_was_told = false;
    let mut lived_on = 0;
    for func in ["eat", "eat_caught"] {
        for chunk in CHUNKS {
            let plugin = loaded(limits, MemoryCheck::EngineLimit).await;
            let result = plugin.invoke(func, &chunk.to_string()).await;
            let after = plugin.invoke("add1", "1").await;
            let reason = plugin
                .shared
                .reason
                .load(std::sync::atomic::Ordering::Relaxed);
            host_was_told |= reason == R_MEMORY;
            if after.is_ok() {
                lived_on += 1;
            }
            report.fact(
                format!("{func}, arrays of {chunk}"),
                format!(
                    "{}; the plugin afterwards: {}",
                    show(&result),
                    if after.is_ok() {
                        "still running".to_owned()
                    } else {
                        show(&after)
                    }
                ),
            );
            report.check(
                format!("{func}/{chunk}: the allocation is refused"),
                result.is_err() || func == "eat_caught",
            );
            let end = plugin.abort(Duration::from_secs(2)).await;
            report.check(format!("{func}/{chunk}: the thread ends"), end.exited);
        }
    }
    report.fact(
        "plugins still running after hitting the limit",
        format!("{lived_on} of 8"),
    );
    report.fact(
        "did the host ever learn the reason was memory",
        if host_was_told { "yes" } else { "no" },
    );
    report.fact(
        "RSS before / peak",
        format!("{base:.0} MB / {:.0} MB", peak_rss_mb()),
    );
    report.check(
        "peak RSS stays near the limit",
        peak_rss_mb() < base + 64.0 + 40.0,
    );
}

pub async fn mem_flagging(report: &mut Report) {
    let limits = memory_limits();
    let base = rss_mb();
    report.fact(
        "memory limit",
        format!(
            "{} MB, counting allocator that raises a flag",
            limits.memory >> 20
        ),
    );
    for func in ["eat", "eat_caught"] {
        for chunk in CHUNKS {
            let plugin = loaded(limits, MemoryCheck::FlaggingAllocator).await;
            let started = Instant::now();
            let result = plugin.invoke(func, &chunk.to_string()).await;
            let took = started.elapsed();
            let end = plugin.wait_exit(Duration::from_secs(5)).await;
            report.fact(
                format!("{func}, arrays of {chunk}"),
                format!(
                    "{} after {}; thread ended: {}",
                    show(&result),
                    ms(took),
                    end.exited
                ),
            );
            report.check(
                format!("{func}/{chunk}: the call ends as Aborted(memory-limit)"),
                aborted_for(&result, R_MEMORY),
            );
            report.check(
                format!("{func}/{chunk}: the thread ends by itself"),
                end.exited,
            );
        }
    }
    report.fact(
        "RSS before / peak",
        format!("{base:.0} MB / {:.0} MB", peak_rss_mb()),
    );
    report.check(
        "peak RSS stays near the limit",
        peak_rss_mb() < base + 64.0 + 40.0,
    );
}

/// Memory comes back when an aborted plugin's runtime is dropped.
pub async fn mem_returned(report: &mut Report) {
    // Not about time: wide limits, so a busy machine cannot cause a timeout.
    let limits = Limits {
        cpu: Duration::from_secs(20),
        await_: Duration::from_secs(30),
        ..Limits::probe()
    };
    let base = rss_mb();
    let mut held_rss = 0.0f64;
    let mut after_first = 0.0;
    for round in 0..20 {
        let plugin = loaded(limits, MemoryCheck::EngineLimit).await;
        let held = plugin.invoke("hold", "48").await;
        assert_eq!(held, Ok("48".into()));
        held_rss = held_rss.max(rss_mb());
        let end = plugin.abort(Duration::from_secs(2)).await;
        assert!(end.exited);
        if round == 0 {
            after_first = rss_mb();
        }
    }
    let after_all = rss_mb();
    report.fact("RSS at start", format!("{base:.0} MB"));
    report.fact(
        "RSS while a plugin holds 48 MB",
        format!("{held_rss:.0} MB"),
    );
    report.fact("RSS after aborting it", format!("{after_first:.0} MB"));
    report.fact("RSS after 20 such rounds", format!("{after_all:.0} MB"));
    report.check("the memory is returned", after_all < base + 16.0);
}

pub async fn teardown_idle(report: &mut Report) {
    let limits = Limits {
        await_: Duration::from_secs(30),
        ..Limits::probe()
    };
    let plugin = loaded(limits, MemoryCheck::EngineLimit).await;
    assert_eq!(plugin.invoke("set_timers", "50").await, Ok("50".into()));
    let mut pending = Vec::new();
    for func in ["never", "never", "host_never", "host_sleep"] {
        let plugin = plugin.clone();
        pending.push(tokio::spawn(
            async move { plugin.invoke(func, "60000").await },
        ));
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let threads_before = thread_count();

    let started = Instant::now();
    let end = plugin.abort(Duration::from_secs(2)).await;
    let mut outcomes = Vec::new();
    for call in pending {
        outcomes.push(call.await.unwrap());
    }
    let settled = started.elapsed();
    report.fact("idle plugin with 4 calls pending and 50 timers", "abort");
    report.fact(
        "  thread ended",
        format!("{} after {}", end.exited, ms(end.waited)),
    );
    if let Some(exit) = &end.report {
        report.fact("  exit reason", reason_name(exit.reason));
        report.fact("  dropping context and runtime took", ms(exit.drop_time));
    }
    report.fact(
        "  pending calls",
        format!("{} after {}", show(&outcomes[0]), ms(settled)),
    );
    report.fact(
        "  threads before / after",
        format!("{threads_before} / {}", thread_count()),
    );
    report.check(
        "the thread ends at once",
        end.exited && end.waited < Duration::from_millis(100),
    );
    report.check(
        "every pending call ends as Aborted(host-abort)",
        outcomes.iter().all(|o| aborted_for(o, R_HOST)),
    );
    report.check("one thread fewer", thread_count() == threads_before - 1);
}

pub async fn teardown_busy(report: &mut Report) {
    // A long CPU limit, so only the host's abort can stop the loop.
    let limits = Limits {
        cpu: Duration::from_secs(30),
        await_: Duration::from_secs(30),
        ..Limits::probe()
    };
    let plugin = loaded(limits, MemoryCheck::EngineLimit).await;
    let call = {
        let plugin = plugin.clone();
        tokio::spawn(async move { plugin.invoke("spin", "0").await })
    };
    tokio::time::sleep(Duration::from_millis(150)).await;
    let end = plugin.abort(Duration::from_secs(5)).await;
    let result = call.await.unwrap();
    report.fact("plugin in a JS loop", "abort");
    report.fact(
        "  thread ended",
        format!("{} after {}", end.exited, ms(end.waited)),
    );
    report.fact("  the running call", show(&result));
    report.check(
        "the loop is interrupted within 50 ms",
        end.exited && end.waited < Duration::from_millis(50),
    );
    report.check(
        "the running call ends as Aborted(host-abort)",
        aborted_for(&result, R_HOST),
    );
}

/// A loop whose rounds are spent inside a built-in: the interrupt handler is
/// asked only every 10000 branches and calls, so the interrupt lands late.
/// The host's watchdog releases the caller without waiting for it.
pub async fn teardown_native(report: &mut Report) {
    let limits = Limits {
        await_: Duration::from_secs(120),
        ..Limits::probe()
    };
    let plugin = loaded(limits, MemoryCheck::EngineLimit).await;
    report.fact(
        "CPU limit / grace before the host gives up / await limit",
        format!(
            "{} / {} / {}",
            ms(limits.cpu),
            ms(limits.stuck_grace),
            ms(limits.await_)
        ),
    );

    let started = Instant::now();
    let result = plugin.invoke("stringify_loop", "8000").await;
    let returned = started.elapsed();
    let busy = plugin.shared.busy_for();
    report.fact(
        "invoke an endless loop of JSON.stringify (about 9 ms a round)",
        format!("{} after {}", show(&result), ms(returned)),
    );
    report.fact(
        "  at that moment the thread is still busy, for",
        busy.map(ms).unwrap_or_else(|| "no: it is idle".to_owned()),
    );
    let after = plugin.invoke("add1", "1").await;
    report.fact("  a further call", show(&after));

    let end = plugin.abort(Duration::from_millis(500)).await;
    report.fact(
        "host abort, wait 500 ms for the thread",
        if end.exited {
            "it ended".to_owned()
        } else {
            "still running: stop waiting".to_owned()
        },
    );
    let late = plugin.wait_exit(Duration::from_secs(150)).await;
    let total = started.elapsed();
    report.fact(
        "the thread ended by itself",
        format!("{} at {} after the call started", late.exited, ms(total)),
    );
    report.fact(
        "  so the interrupt landed",
        format!(
            "{} after the CPU limit",
            ms(total.saturating_sub(limits.cpu))
        ),
    );
    if let Some(exit) = &late.report {
        report.fact("  exit reason", reason_name(exit.reason));
        report.fact(
            "  interrupt handler was asked",
            format!("{} times", exit.polls),
        );
    }
    let over = limits.cpu + limits.stuck_grace;
    report.check(
        "the watchdog releases the caller at limit + grace",
        aborted_for(&result, R_CPU)
            && returned >= over
            && returned < over + Duration::from_millis(150),
    );
    report.check("the thread is still running at that moment", busy.is_some());
    report.check(
        "further calls fail at once",
        matches!(after, Err(CallError::Aborted(_))),
    );
    report.check(
        "the caller is released before the thread ends",
        returned < total,
    );
    report.check(
        "the thread ends once the engine asks the handler again",
        late.exited,
    );
}

/// One built-in call that runs past the limit and then returns normally.
pub async fn cpu_one_long_builtin(report: &mut Report) {
    let limits = Limits {
        cpu: Duration::from_millis(500),
        await_: Duration::from_secs(20),
        ..Limits::probe()
    };
    let plugin = loaded(limits, MemoryCheck::EngineLimit).await;
    let started = Instant::now();
    let result = plugin.invoke("one_long_sort", "7000000").await;
    let took = started.elapsed();
    let still_busy = plugin.shared.busy_for().is_some();
    let end = plugin.wait_exit(Duration::from_secs(10)).await;
    let ended_at = started.elapsed();
    let ignored = plugin
        .shared
        .ignored_after_stop
        .load(std::sync::atomic::Ordering::Relaxed);
    report.fact(
        "CPU limit / grace before the host gives up",
        format!("{} / {}", ms(limits.cpu), ms(limits.stuck_grace)),
    );
    report.fact(
        "sort a Float64Array of 7e6 in one call (more than 1 s)",
        format!("{} after {}", show(&result), ms(took)),
    );
    report.fact(
        "  the thread at that moment",
        if still_busy { "still sorting" } else { "idle" },
    );
    report.fact(
        "thread ended",
        format!("{} at {}", end.exited, ms(ended_at)),
    );
    if let Some(exit) = &end.report {
        report.fact("  exit reason", reason_name(exit.reason));
        report.fact("  detail", exit.detail.lines().next().unwrap_or("").trim());
    }
    report.fact("results JS tried to send after the limit, ignored", ignored);
    let over = limits.cpu + limits.stuck_grace;
    report.check(
        "the caller is released at limit + grace, as Aborted(cpu-limit)",
        aborted_for(&result, R_CPU) && took >= over && took < over + Duration::from_millis(150),
    );
    report.check(
        "the sort itself was not interrupted",
        still_busy && ended_at > took,
    );
    report.check("the thread ends by itself after the sort", end.exited);
}

/// A plugin burning CPU does not slow another plugin down.
pub async fn isolation(report: &mut Report) {
    async fn latencies(plugin: &Plugin, count: usize) -> Vec<Duration> {
        let mut all = Vec::with_capacity(count);
        for i in 0..count {
            let started = Instant::now();
            let result = plugin.invoke("add1", &i.to_string()).await;
            assert_eq!(result, Ok((i + 1).to_string()));
            all.push(started.elapsed());
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        all.sort();
        all
    }
    fn summary(sorted: &[Duration]) -> String {
        let at = |q: f64| sorted[((sorted.len() - 1) as f64 * q) as usize];
        format!(
            "p50 {:.2} ms, p99 {:.2} ms, max {:.2} ms",
            at(0.5).as_secs_f64() * 1000.0,
            at(0.99).as_secs_f64() * 1000.0,
            sorted[sorted.len() - 1].as_secs_f64() * 1000.0
        )
    }

    let quiet = loaded(Limits::probe(), MemoryCheck::EngineLimit).await;
    let alone = latencies(&quiet, 400).await;

    let burn_limits = Limits {
        cpu: Duration::from_millis(1500),
        await_: Duration::from_secs(10),
        ..Limits::probe()
    };
    let mut burners = Vec::new();
    for _ in 0..4 {
        let plugin = loaded(burn_limits, MemoryCheck::EngineLimit).await;
        burners.push(tokio::spawn(
            async move { plugin.invoke("spin", "0").await },
        ));
    }
    let beside = latencies(&quiet, 400).await;
    let mut aborted = 0;
    for burner in burners {
        if aborted_for(&burner.await.unwrap(), R_CPU) {
            aborted += 1;
        }
    }
    report.fact("400 calls, plugin alone", summary(&alone));
    report.fact("400 calls, beside 4 plugins in a loop", summary(&beside));
    report.fact(
        "looping plugins aborted by their CPU limit",
        format!("{aborted} of 4"),
    );
    report.check("the looping plugins are aborted", aborted == 4);
    report.check(
        "the quiet plugin's worst call stays under 20 ms",
        beside[beside.len() - 1] < Duration::from_millis(20),
    );
    quiet.abort(Duration::from_secs(2)).await;
}

/// Many plugins started and aborted in a row leave nothing behind.
pub async fn cycles(report: &mut Report) {
    let threads_before = thread_count();
    let mut rss_early = 0.0;
    let mut not_exited = 0;
    let rounds = 600;
    for round in 0..rounds {
        let check = if round % 2 == 0 {
            MemoryCheck::EngineLimit
        } else {
            MemoryCheck::FlaggingAllocator
        };
        // Only the CPU-limit rounds are about time. The others get limits so
        // wide that a busy machine cannot turn them into a timeout.
        let limits = Limits {
            cpu: if round % 4 == 0 {
                Duration::from_millis(20)
            } else {
                Duration::from_secs(20)
            },
            await_: Duration::from_secs(30),
            ..Limits::probe()
        };
        let plugin = loaded(limits, check).await;
        assert_eq!(plugin.invoke("add1", "1").await, Ok("2".into()));
        let end = match round % 4 {
            0 => {
                let result = plugin.invoke("spin", "0").await;
                assert!(aborted_for(&result, R_CPU), "{result:?}");
                plugin.wait_exit(Duration::from_secs(5)).await
            }
            1 => {
                let result = plugin.invoke("eat", "100000").await;
                assert!(aborted_for(&result, R_MEMORY), "{result:?}");
                plugin.wait_exit(Duration::from_secs(5)).await
            }
            2 => {
                assert_eq!(plugin.invoke("hold", "8").await, Ok("8".into()));
                let _ = plugin.invoke("set_timers", "20").await;
                plugin.abort(Duration::from_secs(5)).await
            }
            _ => plugin.abort(Duration::from_secs(5)).await,
        };
        if !end.exited {
            not_exited += 1;
        }
        if round == 39 {
            rss_early = rss_mb();
        }
    }
    // Let the per-plugin host tasks notice their channel closed.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let rss_late = rss_mb();
    report.fact("plugins started and aborted", rounds);
    report.fact(
        "  ways they ended",
        "CPU limit, memory limit, abort while holding 8 MB and timers, abort while idle",
    );
    report.fact("  threads that did not end", not_exited);
    report.fact(
        "threads before / after",
        format!("{threads_before} / {}", thread_count()),
    );
    report.fact(
        "RSS after 40 / after 600",
        format!("{rss_early:.0} MB / {rss_late:.0} MB"),
    );
    report.check("every thread ended", not_exited == 0);
    report.check("no thread is left over", thread_count() <= threads_before);
    report.check("RSS does not keep growing", rss_late < rss_early + 16.0);
}
