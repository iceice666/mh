//! Dispose timeouts, panics and the leak check. Each test names the completion
//! condition of `plans/milestones.md` step 1 that it covers.

mod common;

use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use common::{Alpha, Beta, Record, Thing, capture_logs, plugin, probe, state, status};
use mh_core::{
    Callback, Error, Event, Gone, Interception, Limits, Manifest, Notification, PluginState,
    RejectCause, Runtime, ServiceKey,
};
use tokio::time::Instant;

struct Ping;

impl Event for Ping {
    const NAME: &'static str = "test.ping";
    type Mode = Notification;
}

struct Check;

impl Event for Check {
    const NAME: &'static str = "test.check";
    type Mode = Interception;
}

/// A plugin named `stuck` that provides `Alpha`. Its second effect never finishes.
/// `service` gets a weak pointer to the object that it provides.
fn stuck(record: &Record, service: &Arc<Mutex<Weak<Thing>>>) -> Arc<dyn mh_core::Plugin> {
    let (record, service) = (record.clone(), service.clone());
    plugin(Manifest::new("stuck").provides::<dyn Alpha>(), move |ctx| {
        let (record, service) = (record.clone(), service.clone());
        async move {
            let thing = Arc::new(Thing(1));
            *service.lock().unwrap() = Arc::downgrade(&thing);
            ctx.provide::<dyn Alpha>(thing)?;
            let (first, third) = (record.clone(), record.clone());
            ctx.effect(async move { first.push("stuck: first effect") })?;
            ctx.effect(std::future::pending())?;
            ctx.effect(async move { third.push("stuck: third effect") })?;
            Ok(())
        }
    })
}

/// A plugin with one effect, which records `label`.
fn tidy(manifest: Manifest, record: &Record, label: &'static str) -> Arc<dyn mh_core::Plugin> {
    let record = record.clone();
    plugin(manifest, move |ctx| {
        let record = record.clone();
        async move {
            ctx.effect(async move { record.push(label) })?;
            Ok(())
        }
    })
}

/// Dispose 超時的插件變成 Unclean 而且不能再啟用，其他插件照常 dispose。
/// Dispose 超時時，後面的 effect 仍然執行，Service 仍然被釋放，消費者停在 Pending。
#[tokio::test(start_paused = true)]
async fn dispose_timeout_makes_the_plugin_unclean_and_the_rest_goes_on() {
    let (logs, _guard) = capture_logs();
    let record = Record::default();
    let runtime = Runtime::new();
    let service = Arc::new(Mutex::new(Weak::new()));
    runtime.add(stuck(&record, &service)).unwrap();
    let consumer = Manifest::new("consumer").requires::<dyn Alpha>();
    runtime
        .add(tidy(consumer, &record, "consumer: effect"))
        .unwrap();
    runtime
        .add(tidy(Manifest::new("other"), &record, "other: effect"))
        .unwrap();
    runtime.start().await.unwrap();
    assert!(service.lock().unwrap().upgrade().is_some());

    let start = Instant::now();
    assert_eq!(
        runtime.disable("stuck").await.unwrap_err(),
        Error::Unclean("stuck".to_string())
    );
    // The runtime let go of the Service, although the dispose was not clean.
    assert!(service.lock().unwrap().upgrade().is_none());
    // The dispose gave up after its limit of 5 seconds, not earlier and not never.
    assert_eq!(start.elapsed(), Limits::default().dispose_timeout);
    // The consumer went first. The effect after the stuck one still ran.
    assert_eq!(
        record.entries(),
        [
            "consumer: effect",
            "stuck: third effect",
            "stuck: first effect"
        ]
    );
    let stuck = status(&runtime, "stuck");
    assert_eq!(stuck.state, PluginState::Unclean);
    assert!(stuck.error.is_some());
    assert!(logs.any_contains("did not end cleanly"));

    // The Service was released, so the consumer waits. It does not start again on a
    // provider that did not end cleanly.
    let consumer = status(&runtime, "consumer");
    assert_eq!(consumer.state, PluginState::Pending);
    assert_eq!(consumer.waiting_for, [ServiceKey::of::<dyn Alpha>()]);

    assert_eq!(
        runtime.enable("stuck").await.unwrap_err(),
        Error::Unclean("stuck".to_string())
    );
    assert_eq!(state(&runtime, "stuck"), PluginState::Unclean);

    // The other plugins are disposed as usual.
    assert_eq!(state(&runtime, "other"), PluginState::Active);
    runtime.shutdown().await;
    assert_eq!(record.count("other: effect"), 1);
    assert_eq!(state(&runtime, "other"), PluginState::Disabled);
    assert_eq!(state(&runtime, "stuck"), PluginState::Unclean);
}

/// After the time of the dispose is over, each effect that is left gets a short limit
/// of its own, so a second stuck effect cannot hold up the rest either.
#[tokio::test(start_paused = true)]
async fn each_effect_after_the_timeout_has_its_own_limit() {
    let record = Record::default();
    let for_plugin = record.clone();
    let p = plugin(Manifest::new("p"), move |ctx| {
        let record = for_plugin.clone();
        async move {
            ctx.effect(async move { record.push("first effect") })?;
            ctx.effect(std::future::pending())?;
            ctx.effect(std::future::pending())?;
            Ok(())
        }
    });
    let runtime = Runtime::new();
    runtime.add(p).unwrap();
    runtime.start().await.unwrap();

    let start = Instant::now();
    runtime.disable("p").await.unwrap_err();
    let limits = Limits::default();
    assert_eq!(
        start.elapsed(),
        limits.dispose_timeout + limits.effect_timeout
    );
    assert_eq!(record.entries(), ["first effect"]);
}

/// 單獨 dispose 一個子 scope 而超時，`child.dispose()` 回傳錯誤，父插件維持 Active，
/// 同名的子 scope 不能再開；父插件 dispose 完之後也標成 Unclean。
#[tokio::test(start_paused = true)]
async fn unclean_child_keeps_its_name_and_makes_the_plugin_unclean_later() {
    let record = Record::default();
    let (host, cell) = probe(Manifest::new("host"));
    let runtime = Runtime::new();
    runtime.add(host).unwrap();
    runtime.start().await.unwrap();
    let ctx = cell.get();
    let undo = record.clone();
    ctx.effect(async move { undo.push("host effect") }).unwrap();

    let kid = ctx.child("kid").unwrap();
    kid.effect(std::future::pending()).unwrap();
    assert_eq!(
        kid.dispose().await.unwrap_err(),
        Error::DisposeTimedOut("host/kid".to_string())
    );
    assert_eq!(state(&runtime, "host"), PluginState::Active);
    assert_eq!(
        ctx.child("kid").unwrap_err(),
        Error::ChildUnclean {
            scope: "host".to_string(),
            name: "kid".to_string(),
        }
    );
    ctx.child("other").unwrap();

    assert_eq!(
        runtime.disable("host").await.unwrap_err(),
        Error::Unclean("host".to_string())
    );
    assert_eq!(record.entries(), ["host effect"]);
    assert_eq!(state(&runtime, "host"), PluginState::Unclean);
}

/// `apply`、handler、task、callback、effect 裡的 panic 都不會讓 runtime 結束。
#[tokio::test]
async fn panics_in_plugin_code_do_not_end_the_runtime() {
    let (logs, _guard) = capture_logs();
    let record = Record::default();
    let slot: Arc<Mutex<Option<Callback<(), u32>>>> = Arc::default();
    let runtime = Runtime::new();

    let broken = plugin(Manifest::new("broken"), |ctx| async move {
        ctx.effect(async {})?;
        panic!("apply bug")
    });
    let (for_plugin, for_slot) = (record.clone(), slot.clone());
    let rough = plugin(Manifest::new("rough"), move |ctx| {
        let (record, slot) = (for_plugin.clone(), for_slot.clone());
        async move {
            ctx.on::<Ping>(|_event: Arc<Ping>| async { panic!("notification bug") })?;
            ctx.on::<Check>(|_event: Check| async { panic!("interception bug") })?;
            ctx.spawn(async { panic!("task bug") })?;
            *slot.lock().unwrap() = Some(ctx.callback(|()| async { panic!("callback bug") }));
            let (first, third) = (record.clone(), record.clone());
            ctx.effect(async move { first.push("first effect") })?;
            ctx.effect(async { panic!("effect bug") })?;
            ctx.effect(async move { third.push("third effect") })?;
            Ok(())
        }
    });
    let (sender, cell) = probe(Manifest::new("sender"));
    runtime.add(broken).unwrap();
    runtime.add(rough).unwrap();
    runtime.add(sender).unwrap();
    runtime.start().await.unwrap();

    // `apply`: the plugin is `Failed`.
    let broken = status(&runtime, "broken");
    assert_eq!(broken.state, PluginState::Failed);
    assert_eq!(broken.error.as_deref(), Some("apply panicked: apply bug"));

    // Task: logged, the plugin stays active.
    common::until("the task panic is logged", || logs.any_contains("task bug")).await;
    assert_eq!(state(&runtime, "rough"), PluginState::Active);

    // Handlers: an error of the handler.
    let sender = cell.get();
    sender.emit(Ping).await;
    assert!(logs.any_contains("notification bug"));
    let rejected = sender.emit(Check).await.err().unwrap();
    assert_eq!(rejected.by, "rough");
    assert!(matches!(&rejected.cause, RejectCause::Error(e) if e.contains("interception bug")));

    // Callback: logged, the caller gets `Gone`, and the scope lives on.
    let callback = slot.lock().unwrap().clone().unwrap();
    assert_eq!(callback.call(()).await, Err(Gone));
    assert!(logs.any_contains("callback bug"));
    assert_eq!(state(&runtime, "rough"), PluginState::Active);

    // Effect: logged, the other effects still run, and the plugin ends cleanly.
    runtime.disable("rough").await.unwrap();
    assert_eq!(record.entries(), ["third effect", "first effect"]);
    assert!(logs.any_contains("effect bug"));
    assert_eq!(state(&runtime, "rough"), PluginState::Disabled);

    // The runtime still works.
    runtime.enable("rough").await.unwrap();
    assert_eq!(state(&runtime, "rough"), PluginState::Active);
    runtime.shutdown().await;
}

const LEAK: &str = "a Service is still referenced after its provider was disposed";

/// A plugin that provides one object under two contracts.
fn two_contracts() -> Arc<dyn mh_core::Plugin> {
    let manifest = Manifest::new("provider")
        .provides::<dyn Alpha>()
        .provides::<dyn Beta>();
    plugin(manifest, |ctx| async move {
        let thing = Arc::new(Thing(3));
        ctx.provide::<dyn Alpha>(thing.clone())?;
        ctx.provide::<dyn Beta>(thing.clone())?;
        // The provider also keeps the object in a task of its own.
        ctx.spawn(async move {
            let _thing = thing;
            std::future::pending::<()>().await;
        })?;
        Ok(())
    })
}

/// 一個物件提供兩個 contract 時，洩漏檢查不誤報。
#[cfg(debug_assertions)]
#[tokio::test(start_paused = true)]
async fn leak_check_accepts_one_object_under_two_contracts() {
    let (logs, _guard) = capture_logs();
    let runtime = Runtime::new();
    runtime.add(two_contracts()).unwrap();
    // The consumer keeps the Services where the rules allow: in a task, a handler, a
    // callback and an effect.
    let manifest = Manifest::new("consumer")
        .requires::<dyn Alpha>()
        .requires::<dyn Beta>();
    let consumer = plugin(manifest, |ctx| async move {
        let alpha = ctx.require::<dyn Alpha>()?;
        let beta = ctx.require::<dyn Beta>()?;
        let in_task = alpha.clone();
        ctx.spawn(async move {
            let _alpha = in_task;
            std::future::pending::<()>().await;
        })?;
        let in_handler = alpha.clone();
        ctx.on::<Ping>(move |_event: Arc<Ping>| {
            let _value = in_handler.value();
            async { Ok(()) }
        })?;
        let in_callback = alpha.clone();
        let callback = ctx.callback(move |()| {
            let value = in_callback.value();
            async move { value }
        });
        assert_eq!(callback.call(()).await, Ok(3));
        ctx.effect(async move {
            let _keep = (alpha, beta, callback);
        })?;
        Ok(())
    });
    runtime.add(consumer).unwrap();
    runtime.start().await.unwrap();
    assert_eq!(state(&runtime, "consumer"), PluginState::Active);

    runtime.disable("provider").await.unwrap();
    assert_eq!(state(&runtime, "provider"), PluginState::Disabled);
    assert!(!logs.any_contains(LEAK), "{:?}", logs.entries());
}

/// 消費者真的留下 `Arc` 時會警告。
#[cfg(debug_assertions)]
#[tokio::test(start_paused = true)]
async fn leak_check_warns_when_a_consumer_keeps_a_service() {
    let (logs, _guard) = capture_logs();
    let runtime = Runtime::new();
    runtime.add(two_contracts()).unwrap();
    // This consumer puts the Service into something that outlives its scope.
    let kept: Arc<Mutex<Option<Arc<dyn Alpha>>>> = Arc::default();
    let for_plugin = kept.clone();
    let hoarder = plugin(
        Manifest::new("hoarder").requires::<dyn Alpha>(),
        move |ctx| {
            let kept = for_plugin.clone();
            async move {
                *kept.lock().unwrap() = Some(ctx.require::<dyn Alpha>()?);
                Ok(())
            }
        },
    );
    runtime.add(hoarder).unwrap();
    let (bystander, _) = probe(Manifest::new("bystander").requires::<dyn Beta>());
    runtime.add(bystander).unwrap();
    runtime.start().await.unwrap();

    runtime.disable("provider").await.unwrap();
    let warnings: Vec<String> = logs
        .entries()
        .into_iter()
        .filter(|entry| entry.contains(LEAK))
        .collect();
    // The object is shared by both contracts, so both are reported, each with the
    // plugins that require it.
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    let alpha = warnings.iter().find(|w| w.contains("Alpha")).unwrap();
    assert!(alpha.contains("consumers=hoarder "), "{alpha}");
    assert!(alpha.contains("provider=\"provider\""), "{alpha}");
    let beta = warnings.iter().find(|w| w.contains("Beta")).unwrap();
    assert!(beta.contains("consumers=bystander "), "{beta}");
    assert!(kept.lock().unwrap().is_some());

    // Without the stray `Arc` the next dispose is quiet.
    *kept.lock().unwrap() = None;
    runtime.enable("provider").await.unwrap();
    *kept.lock().unwrap() = None;
    runtime.disable("provider").await.unwrap();
    assert_eq!(
        logs.entries().iter().filter(|e| e.contains(LEAK)).count(),
        2
    );
}

/// A limit of the runtime can be changed.
#[tokio::test(start_paused = true)]
async fn limits_can_be_changed() {
    let runtime = Runtime::with_limits(Limits {
        dispose_timeout: Duration::from_millis(200),
        ..Limits::default()
    });
    let p = plugin(Manifest::new("p"), |ctx| async move {
        ctx.effect(std::future::pending())?;
        Ok(())
    });
    runtime.add(p).unwrap();
    runtime.start().await.unwrap();
    let start = Instant::now();
    runtime.disable("p").await.unwrap_err();
    assert_eq!(start.elapsed(), Duration::from_millis(200));
}

/// A call that blocks its thread cannot be cancelled. Its caller still gets `Gone`
/// when the scope is disposed, and does not wait for the call.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn caller_of_a_blocking_callback_gets_gone_when_the_scope_ends() {
    let slot: Arc<Mutex<Option<Callback<(), u32>>>> = Arc::default();
    let entered = common::Gate::new();
    let runtime = Runtime::with_limits(Limits {
        dispose_timeout: Duration::from_millis(100),
        ..Limits::default()
    });
    let (for_slot, for_entered) = (slot.clone(), entered.clone());
    let blocking = plugin(Manifest::new("blocking"), move |ctx| {
        let (slot, entered) = (for_slot.clone(), for_entered.clone());
        async move {
            *slot.lock().unwrap() = Some(ctx.callback(move |()| {
                let entered = entered.clone();
                async move {
                    entered.open();
                    std::thread::sleep(Duration::from_millis(1500));
                    1
                }
            }));
            Ok(())
        }
    });
    runtime.add(blocking).unwrap();
    runtime.start().await.unwrap();
    let callback = slot.lock().unwrap().clone().unwrap();

    let start = std::time::Instant::now();
    let call = tokio::spawn(async move { callback.call(()).await });
    entered.wait().await;
    // The call does not stop, so the plugin is not clean.
    assert_eq!(
        runtime.disable("blocking").await.unwrap_err(),
        Error::Unclean("blocking".to_string())
    );
    assert_eq!(call.await.unwrap(), Err(Gone));
    assert!(
        start.elapsed() < Duration::from_millis(1000),
        "{:?}",
        start.elapsed()
    );
}

/// A runtime that is dropped without `shutdown` stops the tasks of its plugins and
/// drops what their scopes hold. The effects do not run.
#[tokio::test]
async fn dropped_runtime_lets_go_of_its_scopes() {
    struct DropNote(Record, &'static str);

    impl Drop for DropNote {
        fn drop(&mut self) {
            self.0.push(self.1);
        }
    }

    let record = Record::default();
    let runtime = Runtime::new();
    let for_plugin = record.clone();
    let p = plugin(Manifest::new("p"), move |ctx| {
        let record = for_plugin.clone();
        async move {
            // Each of these holds a context of the scope that owns it.
            let (in_effect, note) = (ctx.clone(), DropNote(record.clone(), "effect dropped"));
            ctx.effect(async move {
                let _keep = (in_effect, &note);
                note.0.push("effect ran");
            })?;
            let (in_task, note) = (ctx.clone(), DropNote(record.clone(), "task dropped"));
            ctx.spawn(async move {
                let _keep = (in_task, note);
                std::future::pending::<()>().await;
            })?;
            Ok(())
        }
    });
    runtime.add(p).unwrap();
    runtime.start().await.unwrap();

    drop(runtime);
    common::until("the task is dropped", || record.count("task dropped") == 1).await;
    assert_eq!(record.count("effect dropped"), 1);
    assert_eq!(record.count("effect ran"), 0);
}

/// A panic in the `Drop` of a handler does not stop the dispose: the tasks are still
/// cancelled and the effects still run.
#[tokio::test(start_paused = true)]
async fn panic_in_the_drop_of_a_handler_does_not_stop_the_dispose() {
    struct PanicOnDrop;

    impl Drop for PanicOnDrop {
        fn drop(&mut self) {
            panic!("handler drop bug");
        }
    }

    let (logs, _guard) = capture_logs();
    let record = Record::default();
    let runtime = Runtime::new();
    let for_plugin = record.clone();
    let p = plugin(Manifest::new("p"), move |ctx| {
        let record = for_plugin.clone();
        async move {
            let bomb = PanicOnDrop;
            ctx.on::<Ping>(move |_event: Arc<Ping>| {
                let _keep = &bomb;
                async { Ok(()) }
            })?;
            ctx.effect(async move { record.push("effect") })?;
            Ok(())
        }
    });
    runtime.add(p).unwrap();
    runtime.start().await.unwrap();

    runtime.disable("p").await.unwrap();
    assert_eq!(record.entries(), ["effect"]);
    assert_eq!(state(&runtime, "p"), PluginState::Disabled);
    assert!(logs.any_contains("handler drop bug"));
}
