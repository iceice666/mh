//! What happens to a program that breaks a limit, and to the host.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::FutureExt as _;
use futures_util::future::BoxFuture;
use js_engine::{
    Engine, Host, InvokeError, InvokeOpts, Level, Limits, Modules, OnCall, Program, StopReason,
};
use serde_json::{Value, json};

const GLUE: &str = r#"
(host) => {
  Object.assign(globalThis, { host, setTimeout: host.setTimeout });
  host.define("eval", (source, cx) => new Function("cx", `return (async () => { ${source} })()`)(cx));
  host.define("import", async (name) => (await import(name)).default);
}
"#;

struct Test;

type Lines = Arc<Mutex<Vec<(Level, String)>>>;

impl Host for Test {
    fn now(&self, name: &str, args: Value) -> Result<Value, String> {
        match name {
            "echo" => Ok(args),
            _ => Err(format!("there is no `{name}`")),
        }
    }

    fn later(&self, name: String, args: Value) -> BoxFuture<'static, Result<Value, String>> {
        async move {
            match name.as_str() {
                "sleep" => {
                    tokio::time::sleep(Duration::from_millis(args.as_u64().unwrap())).await;
                    Ok(args)
                }
                _ => Err(format!("there is no `{name}`")),
            }
        }
        .boxed()
    }
}

fn limits() -> Limits {
    Limits {
        memory: 32 << 20,
        cpu: Duration::from_millis(250),
        grace: Duration::from_millis(300),
    }
}

fn start_with(modules: &[(&str, &str)]) -> (Engine, Lines) {
    let modules: Modules = modules
        .iter()
        .map(|(name, source)| (name.to_string(), source.to_string()))
        .collect();
    let lines = Lines::default();
    let log = lines.clone();
    let program = Program {
        glue: GLUE,
        modules: Arc::new(modules),
        log: Box::new(move |level, text| log.lock().unwrap().push((level, text))),
    };
    let (engine, driver) = Engine::start("test", program, limits(), Arc::new(Test)).unwrap();
    tokio::spawn(driver);
    (engine, lines)
}

fn start() -> Engine {
    start_with(&[]).0
}

async fn eval_with(engine: &Engine, source: &str, opts: InvokeOpts) -> Result<Value, InvokeError> {
    let work = engine.invoke("eval", json!(source), opts);
    let result = tokio::time::timeout(Duration::from_secs(20), work).await;
    result.expect("the host must not hang")
}

async fn eval(engine: &Engine, source: &str) -> Result<Value, InvokeError> {
    eval_with(engine, source, InvokeOpts::default()).await
}

fn limit(millis: u64) -> InvokeOpts {
    InvokeOpts {
        limit: Some(Duration::from_millis(millis)),
        on_call: None,
    }
}

fn sleeper() -> OnCall {
    Arc::new(|name, args: Value| {
        async move {
            tokio::time::sleep(Duration::from_millis(args.as_u64().unwrap_or(0))).await;
            match name.as_str() {
                "fail" => Err("no".to_string()),
                _ => Ok(json!({ "slept": args })),
            }
        }
        .boxed()
    })
}

fn thrown(result: Result<Value, InvokeError>) -> String {
    match result {
        Err(InvokeError::Thrown(thrown)) => thrown.message,
        other => panic!("expected an exception, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn values_go_both_ways() {
    let (engine, lines) = start_with(&[
        ("lib/a.js", "import b from '../b'; export default b + 1"),
        ("b.js", "export default 41"),
    ]);
    assert_eq!(
        eval(&engine, "return { a: [1, 'ü', null] }").await,
        Ok(json!({ "a": [1, "ü", null] }))
    );
    assert_eq!(eval(&engine, "").await, Ok(Value::Null));
    assert_eq!(
        eval(&engine, "return host.now('echo', { x: 1 })").await,
        Ok(json!({ "x": 1 }))
    );
    assert_eq!(
        thrown(eval(&engine, "host.now('nothing')").await),
        "there is no `nothing`"
    );
    assert_eq!(
        eval(&engine, "return await host.later('sleep', 5)").await,
        Ok(json!(5))
    );
    assert_eq!(
        thrown(eval(&engine, "await host.later('x')").await),
        "there is no `x`"
    );
    assert_eq!(
        thrown(eval(&engine, "null.x").await),
        "TypeError: cannot read property 'x' of null"
    );
    assert_eq!(
        thrown(eval(&engine, "return 1n").await),
        "TypeError: BigInt are forbidden in JSON.stringify"
    );
    assert_eq!(
        eval(
            &engine,
            "return new Promise((done) => setTimeout(done, 10, 'late'))"
        )
        .await,
        Ok(json!("late"))
    );
    let import = engine.invoke("import", json!("lib/a.js"), InvokeOpts::default());
    assert_eq!(import.await, Ok(json!(42)));
    let outside = engine.invoke("import", json!("../secret.js"), InvokeOpts::default());
    assert!(outside.await.is_err());
    eval(&engine, "host.log('warn', ['a', { b: 1 }, undefined])")
        .await
        .unwrap();
    assert_eq!(
        *lines.lock().unwrap(),
        [(Level::Warn, "a {\"b\":1} undefined".to_string())]
    );
    assert!(engine.close().await);
}

#[tokio::test(flavor = "multi_thread")]
async fn endless_loops_are_stopped() {
    for source in [
        "for (;;) {}",
        "await null; for (;;) {}",
        "const again = () => void Promise.resolve().then(again); again(); await new Promise(() => {})",
        "for (;;) { try { for (;;) {} } catch {} }",
        "try { for (;;) {} } finally { for (;;) {} }",
    ] {
        let engine = start();
        let began = Instant::now();
        let result = eval(&engine, source).await;
        assert_eq!(
            result,
            Err(InvokeError::Stopped(StopReason::Cpu(limits().cpu))),
            "{source}"
        );
        assert!(
            began.elapsed() < Duration::from_secs(2),
            "{source}: {:?}",
            began.elapsed()
        );
        while !engine.has_ended() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // It stays stopped.
        assert!(matches!(
            eval(&engine, "return 1").await,
            Err(InvokeError::Stopped(_))
        ));
    }
}

/// The engine does not ask the interrupt handler inside of a built-in function.
#[tokio::test(flavor = "multi_thread")]
async fn the_host_does_not_wait_for_built_in_functions() {
    let engine = start();
    let source =
        "const big = Array.from({ length: 1e5 }, (_, i) => i); for (;;) JSON.stringify(big)";
    let began = Instant::now();
    let result = eval(&engine, source).await;
    let waited = began.elapsed();
    assert_eq!(
        result,
        Err(InvokeError::Stopped(StopReason::Cpu(limits().cpu)))
    );
    // 250 ms, 300 ms of grace, and time for a busy machine.
    assert!(waited < Duration::from_millis(1500), "{waited:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn too_much_memory_stops_the_program() {
    for source in [
        "const all = []; for (;;) all.push(new Array(1000).fill(all.length))",
        "try { new ArrayBuffer(1 << 30) } catch {} return 'caught'",
    ] {
        let engine = start();
        let result = eval(&engine, source).await;
        assert_eq!(
            result,
            Err(InvokeError::Stopped(StopReason::Memory(limits().memory))),
            "{source}"
        );
    }
}

/// The engine lets no program catch an error of its own.
#[tokio::test(flavor = "multi_thread")]
async fn an_error_of_the_engine_ends_the_program() {
    let engine = start();
    let source = "try { let text = 'x'; for (;;) text += text } catch {}";
    match eval(&engine, source).await {
        Err(InvokeError::Stopped(StopReason::Broken(error))) => {
            assert!(error.contains("string too long"), "{error}");
        }
        other => panic!("{other:?}"),
    }
}

/// Here in the function that takes the log, which runs on the thread of the program.
#[tokio::test(flavor = "multi_thread")]
async fn a_panic_ends_only_the_program() {
    let program = Program {
        glue: GLUE,
        modules: Arc::default(),
        log: Box::new(|_, _| panic!("a bug of the host")),
    };
    let (engine, driver) = Engine::start("test", program, limits(), Arc::new(Test)).unwrap();
    tokio::spawn(driver);
    let result = eval(&engine, "host.log('info', ['x']); return 1").await;
    assert!(
        matches!(&result, Err(InvokeError::Stopped(StopReason::Broken(_)))),
        "{result:?}"
    );
    assert!(engine.close().await);
}

#[tokio::test(flavor = "multi_thread")]
async fn deep_recursion_is_an_ordinary_error() {
    let engine = start();
    let message = thrown(eval(&engine, "const f = () => f() + 1; f()").await);
    assert!(message.contains("call stack"), "{message}");
    assert_eq!(eval(&engine, "return 1").await, Ok(json!(1)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_promise_that_never_settles_fails_only_its_call() {
    let engine = start();
    let (never, other) = tokio::join!(
        eval_with(&engine, "await new Promise(() => {})", limit(100)),
        eval(&engine, "return await host.later('sleep', 200)"),
    );
    assert_eq!(never, Err(InvokeError::Timeout(Duration::from_millis(100))));
    assert_eq!(other, Ok(json!(200)));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_time_of_nested_calls_does_not_count() {
    let engine = start();
    let with_calls = |millis| InvokeOpts {
        on_call: Some(sleeper()),
        ..limit(millis)
    };
    let result = eval_with(
        &engine,
        "return await cx.call('tool', 400)",
        with_calls(150),
    )
    .await;
    assert_eq!(result, Ok(json!({ "slept": 400 })));
    let result = eval_with(
        &engine,
        "await cx.call('tool', 300); await new Promise(() => {})",
        with_calls(150),
    );
    assert_eq!(
        result.await,
        Err(InvokeError::Timeout(Duration::from_millis(150)))
    );
    let result = eval_with(&engine, "await cx.call('fail', 1)", with_calls(150)).await;
    assert_eq!(thrown(result), "no");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_call_takes_its_nested_calls_along() {
    struct Gone(Arc<Mutex<bool>>);
    impl Drop for Gone {
        fn drop(&mut self) {
            *self.0.lock().unwrap() = true;
        }
    }
    let engine = start();
    let is_gone = Arc::new(Mutex::new(false));
    let flag = is_gone.clone();
    let on_call: OnCall = Arc::new(move |_, _| {
        let gone = Gone(flag.clone());
        async move {
            let _gone = gone;
            std::future::pending().await
        }
        .boxed()
    });
    let opts = InvokeOpts {
        limit: None,
        on_call: Some(on_call),
    };
    let source =
        "globalThis.cx = cx; try { await cx.call('x') } catch (e) { globalThis.seen = e.message }";
    let work = engine.invoke("eval", json!(source), opts);
    let waited = tokio::time::timeout(Duration::from_millis(200), work).await;
    assert!(waited.is_err());
    assert!(*is_gone.lock().unwrap());
    // JavaScript learns it, and the context is of no more use.
    assert_eq!(
        eval(&engine, "return seen").await,
        Ok(json!("the call has ended"))
    );
    assert_eq!(
        thrown(eval(&engine, "await globalThis.cx.call('x')").await),
        "the call has ended"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_answers_all_callers_at_once() {
    let engine = start();
    let waiting = eval(&engine, "await new Promise(() => {})");
    let stop = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        engine.close().await
    };
    let (result, has_ended) = tokio::join!(waiting, stop);
    assert_eq!(result, Err(InvokeError::Stopped(StopReason::Host)));
    assert!(has_ended);
}

/// Values of the program in the host's tables would abort the process here.
#[tokio::test(flavor = "multi_thread")]
async fn many_programs_come_and_go() {
    for round in 0..50 {
        let engine = start();
        let source = "globalThis.keep = [host, cx]; setTimeout(() => keep, 1e6); host.later('sleep', 1e6); return 1";
        assert_eq!(eval(&engine, source).await, Ok(json!(1)));
        assert!(engine.close().await, "round {round}");
    }
}
