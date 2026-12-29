//! The same limits with rquickjs's own future <-> Promise bridge
//! (`AsyncRuntime`, the `futures` feature) instead of an explicit pump.

use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

use rquickjs::{AsyncContext, AsyncRuntime, CatchResultExt, Function, Promise, prelude::Async};

use crate::{Report, harness::thread_count};

async fn sleep_twice(ms: u64) -> u64 {
    tokio::time::sleep(Duration::from_millis(ms)).await;
    ms * 2
}

pub fn run(report: &mut Report) {
    let threads_before = thread_count();
    let handle = std::thread::Builder::new()
        .name("js-plugin".into())
        .stack_size(8 << 20)
        .spawn(|| {
            let mut report = Report::default();
            let tokio = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .expect("tokio");
            tokio.block_on(body(&mut report));
            report
        })
        .expect("spawn");
    match handle.join() {
        Ok(inner) => report.merge(inner),
        Err(_) => report.check("the plugin thread did not panic", false),
    }
    report.fact(
        "threads before / after",
        format!("{threads_before} / {}", thread_count()),
    );
    report.check("the thread is gone", thread_count() == threads_before);
}

async fn body(report: &mut Report) {
    let rt = AsyncRuntime::new().expect("runtime");
    rt.set_memory_limit(64 << 20).await;
    let deadline: Rc<Cell<Option<Instant>>> = Rc::default();
    {
        let deadline = deadline.clone();
        rt.set_interrupt_handler(Some(Box::new(
            move || matches!(deadline.get(), Some(at) if Instant::now() >= at),
        )))
        .await;
    }
    let ctx = AsyncContext::full(&rt).await.expect("context");
    let limit = Duration::from_millis(250);

    // A Rust future awaited from JS, and the JS Promise awaited from Rust.
    let started = Instant::now();
    let bridged = ctx
        .async_with(async |ctx| -> Result<u64, String> {
            let sleep = Function::new(ctx.clone(), Async(sleep_twice))
                .catch(&ctx)
                .map_err(|e| e.to_string())?;
            ctx.globals().set("sleep", sleep).map_err(|e| e.to_string())?;
            let promise: Promise = ctx
                .eval("(async () => { const a = await sleep(20); const b = await sleep(30); return a + b; })()")
                .catch(&ctx)
                .map_err(|e| e.to_string())?;
            promise
                .into_future::<u64>()
                .await
                .catch(&ctx)
                .map_err(|e| e.to_string())
        })
        .await;
    report.fact(
        "JS awaits two Rust futures, Rust awaits the Promise",
        format!(
            "{bridged:?} after {:.0} ms",
            started.elapsed().as_secs_f64() * 1000.0
        ),
    );
    report.check(
        "futures and Promises convert both ways",
        matches!(bridged, Ok(Ok(100))),
    );

    // A Promise that never settles, with the limit kept by the caller.
    let started = Instant::now();
    let waited = tokio::time::timeout(
        limit,
        ctx.async_with(async |ctx| -> Result<u64, String> {
            let promise: Promise = ctx
                .eval("new Promise(() => {})")
                .catch(&ctx)
                .map_err(|e| e.to_string())?;
            promise
                .into_future::<u64>()
                .await
                .catch(&ctx)
                .map_err(|e| e.to_string())
        }),
    )
    .await;
    report.fact(
        "await a Promise that never settles, 250 ms timeout",
        format!(
            "{} after {:.0} ms",
            if waited.is_err() {
                "timed out"
            } else {
                "returned"
            },
            started.elapsed().as_secs_f64() * 1000.0
        ),
    );
    report.check("the caller's timeout works", waited.is_err());
    let still = ctx.with(|ctx| ctx.eval::<i32, _>("1 + 1").ok()).await;
    report.check("the runtime is usable after the timeout", still == Some(2));

    // A synchronous loop.
    deadline.set(Some(Instant::now() + limit));
    let started = Instant::now();
    let looped = ctx
        .async_with(async |ctx| -> Result<(), String> {
            ctx.eval::<(), _>("for (;;) {}")
                .catch(&ctx)
                .map_err(|e| e.to_string().trim().to_owned())
        })
        .await;
    deadline.set(None);
    report.fact(
        "synchronous loop, interrupt at 250 ms",
        format!(
            "{looped:?} after {:.0} ms",
            started.elapsed().as_secs_f64() * 1000.0
        ),
    );
    report.check(
        "the loop is interrupted",
        matches!(&looped, Ok(Err(message)) if message.contains("interrupted")),
    );

    // A loop that runs as a job while Rust awaits the Promise.
    deadline.set(Some(Instant::now() + limit));
    let started = Instant::now();
    let looped = ctx
        .async_with(async |ctx| -> Result<(), String> {
            let promise: Promise = ctx
                .eval("(async () => { await null; for (;;) {} })()")
                .catch(&ctx)
                .map_err(|e| e.to_string())?;
            promise
                .into_future::<()>()
                .await
                .catch(&ctx)
                .map_err(|e| e.to_string().trim().to_owned())
        })
        .await;
    deadline.set(None);
    report.fact(
        "loop inside a job, interrupt at 250 ms",
        format!(
            "{} after {:.0} ms",
            match &looped {
                Ok(inner) => format!("the closure returned {inner:?}"),
                Err(job) => format!("async_with returned a job error: {job}"),
            },
            started.elapsed().as_secs_f64() * 1000.0
        ),
    );
    report.check(
        "that loop is interrupted too",
        started.elapsed() < limit + Duration::from_millis(150),
    );

    // Drop everything with a Promise and a Rust future still pending.
    let pending = ctx
        .async_with(async |ctx| {
            ctx.eval::<Promise, _>("globalThis.p = sleep(60000)")
                .is_ok()
        })
        .await;
    report.check("a long Rust future is pending", matches!(pending, Ok(true)));
    let started = Instant::now();
    drop(ctx);
    drop(rt);
    report.fact(
        "drop context and runtime with a future pending",
        format!(
            "{:.1} ms, no crash",
            started.elapsed().as_secs_f64() * 1000.0
        ),
    );
}
