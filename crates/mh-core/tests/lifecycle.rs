//! Plugin lifecycle and Services. Each test names the completion condition of
//! `plans/milestones.md` step 1 that it covers.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use common::{Alpha, Beta, Gate, Record, Thing, plugin, probe, state, status, until};
use mh_core::{Error, Manifest, PluginState, Runtime, ServiceKey};

fn alpha() -> ServiceKey {
    ServiceKey::of::<dyn Alpha>()
}

/// A plugin that provides `Alpha` and nothing else.
fn alpha_provider(name: &'static str) -> Arc<dyn mh_core::Plugin> {
    plugin(
        Manifest::new(name).provides::<dyn Alpha>(),
        |ctx| async move {
            ctx.provide::<dyn Alpha>(Arc::new(Thing(7)))?;
            Ok(())
        },
    )
}

fn assert_quiet(runtime: &Runtime) {
    for status in runtime.status() {
        assert!(
            !matches!(status.state, PluginState::Applying | PluginState::Disposing),
            "{} is {:?}",
            status.name,
            status.state
        );
    }
}

/// 測試證明 effect 反向執行。
#[tokio::test]
async fn effects_run_in_reverse_order() {
    let record = Record::default();
    let runtime = Runtime::new();
    let for_plugin = record.clone();
    let p = plugin(Manifest::new("p"), move |ctx| {
        let record = for_plugin.clone();
        async move {
            for step in ["first", "second", "third"] {
                let record = record.clone();
                ctx.effect(async move { record.push(step) })?;
            }
            Ok(())
        }
    });
    runtime.add(p).unwrap();
    runtime.start().await.unwrap();
    assert!(record.entries().is_empty());

    runtime.disable("p").await.unwrap();
    assert_eq!(record.entries(), ["third", "second", "first"]);
}

/// 撤回一個 Service 會讓消費者退出，Service 回來後消費者自動重新啟動。
#[tokio::test]
async fn consumer_leaves_when_service_is_withdrawn_and_returns_with_it() {
    let record = Record::default();
    let runtime = Runtime::new();
    let for_plugin = record.clone();
    let consumer = plugin(
        Manifest::new("consumer").requires::<dyn Alpha>(),
        move |ctx| {
            let record = for_plugin.clone();
            async move {
                let alpha = ctx.require::<dyn Alpha>()?;
                record.push(format!("apply {}", alpha.value()));
                ctx.effect(async move { record.push("undo") })?;
                Ok(())
            }
        },
    );
    // The consumer is added first: the order of `add` must not matter.
    runtime.add(consumer).unwrap();
    runtime.add(alpha_provider("provider")).unwrap();
    runtime.start().await.unwrap();
    assert_eq!(state(&runtime, "consumer"), PluginState::Active);
    assert_eq!(record.entries(), ["apply 7"]);

    runtime.disable("provider").await.unwrap();
    assert_quiet(&runtime);
    assert_eq!(state(&runtime, "provider"), PluginState::Disabled);
    let consumer = status(&runtime, "consumer");
    assert_eq!(consumer.state, PluginState::Pending);
    assert_eq!(consumer.waiting_for, [alpha()]);
    assert_eq!(record.entries(), ["apply 7", "undo"]);

    runtime.enable("provider").await.unwrap();
    assert_quiet(&runtime);
    assert_eq!(state(&runtime, "consumer"), PluginState::Active);
    assert_eq!(record.entries(), ["apply 7", "undo", "apply 7"]);
}

/// 提供者在等消費者 dispose 的期間，已經回到 Pending 的消費者不會被重新啟動。
#[tokio::test]
async fn pending_consumer_does_not_restart_while_provider_waits_for_another() {
    let runtime = Runtime::new();
    let fast_applies = Arc::new(AtomicUsize::new(0));
    let gate = Gate::new();

    runtime.add(alpha_provider("provider")).unwrap();
    let applies = fast_applies.clone();
    let fast = plugin(Manifest::new("fast").requires::<dyn Alpha>(), move |_ctx| {
        applies.fetch_add(1, Ordering::SeqCst);
        async { Ok(()) }
    });
    runtime.add(fast).unwrap();
    let for_slow = gate.clone();
    let slow = plugin(Manifest::new("slow").requires::<dyn Alpha>(), move |ctx| {
        let gate = for_slow.clone();
        async move {
            // The dispose of this plugin lasts until the test opens the gate.
            ctx.effect(async move { gate.wait().await })?;
            Ok(())
        }
    });
    runtime.add(slow).unwrap();
    runtime.start().await.unwrap();

    let disable = tokio::spawn({
        let runtime = runtime.clone();
        async move { runtime.disable("provider").await }
    });
    until("fast is pending", || {
        state(&runtime, "fast") == PluginState::Pending
    })
    .await;
    common::settle().await;

    // The provider still waits for `slow`, and its Service counts as gone.
    assert_eq!(state(&runtime, "provider"), PluginState::Disposing);
    assert_eq!(state(&runtime, "slow"), PluginState::Disposing);
    let fast = status(&runtime, "fast");
    assert_eq!(fast.state, PluginState::Pending);
    assert_eq!(fast.waiting_for, [alpha()]);
    assert_eq!(fast_applies.load(Ordering::SeqCst), 1);

    gate.open();
    disable.await.unwrap().unwrap();
    assert_quiet(&runtime);
    assert_eq!(state(&runtime, "provider"), PluginState::Disabled);
    assert_eq!(state(&runtime, "slow"), PluginState::Pending);
    assert_eq!(state(&runtime, "fast"), PluginState::Pending);
    assert_eq!(fast_applies.load(Ordering::SeqCst), 1);
}

/// `apply` 在中途失敗時，已經登記的 effect 全部被撤銷，暫存的 Service 沒有被別的插件看到。
#[tokio::test]
async fn failed_apply_undoes_effects_and_never_shows_its_service() {
    let record = Record::default();
    let gate = Gate::new();
    let runtime = Runtime::new();

    let (for_plugin, for_gate) = (record.clone(), gate.clone());
    let provider = plugin(
        Manifest::new("provider").provides::<dyn Alpha>(),
        move |ctx| {
            let (record, gate) = (for_plugin.clone(), for_gate.clone());
            async move {
                let first = record.clone();
                ctx.effect(async move { first.push("undo first") })?;
                ctx.provide::<dyn Alpha>(Arc::new(Thing(1)))?;
                let second = record.clone();
                ctx.effect(async move { second.push("undo second") })?;
                gate.wait().await;
                anyhow::bail!("no display server")
            }
        },
    );
    let consumer_applies = Arc::new(AtomicUsize::new(0));
    let applies = consumer_applies.clone();
    let consumer = plugin(
        Manifest::new("consumer").requires::<dyn Alpha>(),
        move |_ctx| {
            applies.fetch_add(1, Ordering::SeqCst);
            async { Ok(()) }
        },
    );
    runtime.add(provider).unwrap();
    runtime.add(consumer).unwrap();

    let start = tokio::spawn({
        let runtime = runtime.clone();
        async move { runtime.start().await }
    });
    until("provider is applying", || {
        state(&runtime, "provider") == PluginState::Applying
    })
    .await;
    common::settle().await;
    // The Service is staged, so the consumer still waits.
    assert_eq!(status(&runtime, "consumer").waiting_for, [alpha()]);

    gate.open();
    start.await.unwrap().unwrap();
    assert_quiet(&runtime);
    let provider = status(&runtime, "provider");
    assert_eq!(provider.state, PluginState::Failed);
    assert_eq!(provider.error.as_deref(), Some("no display server"));
    assert_eq!(record.entries(), ["undo second", "undo first"]);
    assert_eq!(state(&runtime, "consumer"), PluginState::Pending);
    assert_eq!(consumer_applies.load(Ordering::SeqCst), 0);

    // A failed plugin is not tried again until the host asks.
    runtime.enable("provider").await.unwrap();
    assert_eq!(state(&runtime, "provider"), PluginState::Failed);
    assert_eq!(record.entries().len(), 4);
}

/// `requires` 有循環時，啟動直接報錯。
#[tokio::test]
async fn cycle_in_requires_is_an_error_at_start() {
    let runtime = Runtime::new();
    let noop = |_ctx| async { Ok(()) };
    let a = Manifest::new("a")
        .provides::<dyn Alpha>()
        .requires::<dyn Beta>();
    let b = Manifest::new("b")
        .provides::<dyn Beta>()
        .requires::<dyn Alpha>();
    runtime.add(plugin(Manifest::new("free"), noop)).unwrap();
    runtime.add(plugin(a, noop)).unwrap();
    runtime.add(plugin(b, noop)).unwrap();

    let error = runtime.start().await.unwrap_err();
    let Error::DependencyCycle(names) = &error else {
        panic!("expected a cycle, got {error}");
    };
    assert_eq!(names, &["a", "b", "a"]);
    // Nothing was started.
    for status in runtime.status() {
        assert_eq!(status.state, PluginState::Pending);
    }

    let runtime = Runtime::new();
    let own = Manifest::new("own")
        .provides::<dyn Alpha>()
        .requires::<dyn Alpha>();
    runtime.add(plugin(own, noop)).unwrap();
    assert_eq!(
        runtime.start().await.unwrap_err(),
        Error::DependencyCycle(vec!["own".to_string(), "own".to_string()])
    );
}

/// `apply` 進行中上游 Service 被撤回時，這次 `apply` 被撤銷，插件回到 Pending。
#[tokio::test]
async fn apply_is_cancelled_when_its_service_is_withdrawn() {
    let record = Record::default();
    let gate = Gate::new();
    let finished = Arc::new(AtomicBool::new(false));
    let runtime = Runtime::new();

    runtime.add(alpha_provider("provider")).unwrap();
    let (for_plugin, for_gate, for_finished) = (record.clone(), gate.clone(), finished.clone());
    let consumer = plugin(
        Manifest::new("consumer").requires::<dyn Alpha>(),
        move |ctx| {
            let (record, gate, finished) =
                (for_plugin.clone(), for_gate.clone(), for_finished.clone());
            async move {
                record.push("apply");
                let undo = record.clone();
                ctx.effect(async move { undo.push("undo") })?;
                gate.wait().await;
                finished.store(true, Ordering::SeqCst);
                Ok(())
            }
        },
    );
    runtime.add(consumer).unwrap();

    let start = tokio::spawn({
        let runtime = runtime.clone();
        async move { runtime.start().await }
    });
    until("consumer is applying", || {
        state(&runtime, "consumer") == PluginState::Applying
    })
    .await;

    runtime.disable("provider").await.unwrap();
    assert_quiet(&runtime);
    start.await.unwrap().unwrap();
    let consumer = status(&runtime, "consumer");
    assert_eq!(consumer.state, PluginState::Pending);
    assert_eq!(consumer.waiting_for, [alpha()]);
    assert_eq!(consumer.error, None);
    assert_eq!(record.entries(), ["apply", "undo"]);
    assert!(!finished.load(Ordering::SeqCst));

    // With the Service back, `apply` runs again from the start.
    gate.open();
    runtime.enable("provider").await.unwrap();
    assert_eq!(state(&runtime, "consumer"), PluginState::Active);
    assert_eq!(record.entries(), ["apply", "undo", "apply"]);
    assert!(finished.load(Ordering::SeqCst));
}

/// 兩個插件宣告同一個 `provides` 時，`start` 報錯。
#[tokio::test]
async fn two_providers_of_one_service_are_an_error_at_start() {
    let runtime = Runtime::new();
    runtime.add(alpha_provider("one")).unwrap();
    runtime.add(alpha_provider("two")).unwrap();
    assert_eq!(
        runtime.start().await.unwrap_err(),
        Error::DuplicateProvider {
            key: alpha(),
            first: "one".to_string(),
            second: "two".to_string(),
        }
    );
}

/// `provide` 或 `require` 沒宣告的 key 回傳錯誤。
#[tokio::test]
async fn undeclared_provide_and_require_return_errors() {
    let runtime = Runtime::new();
    runtime.add(alpha_provider("provider")).unwrap();
    let (plain, cell) = probe(Manifest::new("plain"));
    runtime.add(plain).unwrap();
    runtime.start().await.unwrap();
    let ctx = cell.get();

    assert!(matches!(
        ctx.require::<dyn Alpha>(),
        Err(Error::NotDeclared { list: "requires", key, .. }) if key == alpha()
    ));
    assert!(matches!(
        ctx.provide::<dyn Beta>(Arc::new(Thing(0))),
        Err(Error::NotDeclared {
            list: "provides",
            ..
        })
    ));
}

/// A declared Service can be provided once, and only while `apply` runs.
#[tokio::test]
async fn provide_is_only_possible_once_and_during_apply() {
    let runtime = Runtime::new();
    let cell = Arc::new(std::sync::Mutex::new(None));
    let for_plugin = cell.clone();
    let provider = plugin(
        Manifest::new("provider").provides::<dyn Alpha>(),
        move |ctx| {
            let cell = for_plugin.clone();
            async move {
                ctx.provide::<dyn Alpha>(Arc::new(Thing(1)))?;
                let again = ctx.provide::<dyn Alpha>(Arc::new(Thing(2)));
                assert!(matches!(again, Err(Error::AlreadyProvided { .. })));
                *cell.lock().unwrap() = Some(ctx);
                Ok(())
            }
        },
    );
    runtime.add(provider).unwrap();
    runtime.start().await.unwrap();

    let ctx = cell.lock().unwrap().clone().unwrap();
    assert!(matches!(
        ctx.provide::<dyn Alpha>(Arc::new(Thing(3))),
        Err(Error::ProvideOutsideApply { .. })
    ));
}

/// `apply` 成功卻少了宣告的 Service 時進入 Failed。
#[tokio::test]
async fn apply_that_does_not_provide_a_declared_service_fails() {
    let record = Record::default();
    let runtime = Runtime::new();
    let for_plugin = record.clone();
    let manifest = Manifest::new("half")
        .provides::<dyn Alpha>()
        .provides::<dyn Beta>();
    let half = plugin(manifest, move |ctx| {
        let record = for_plugin.clone();
        async move {
            ctx.provide::<dyn Alpha>(Arc::new(Thing(1)))?;
            ctx.effect(async move { record.push("undo") })?;
            Ok(())
        }
    });
    let (wants_alpha, _) = probe(Manifest::new("wants-alpha").requires::<dyn Alpha>());
    runtime.add(half).unwrap();
    runtime.add(wants_alpha).unwrap();
    runtime.start().await.unwrap();

    let half = status(&runtime, "half");
    assert_eq!(half.state, PluginState::Failed);
    let error = half.error.unwrap();
    assert!(error.contains("Beta"), "{error}");
    assert_eq!(record.entries(), ["undo"]);
    // The Service that it did provide was never published.
    assert_eq!(state(&runtime, "wants-alpha"), PluginState::Pending);
}

/// `Runtime` 能停用和重新啟用一個插件，並回報 Pending 的插件在等哪個 Service；
/// `start`、`enable`、`disable` 回傳時沒有插件在 Applying 或 Disposing。
#[tokio::test]
async fn runtime_disables_enables_and_reports_what_pending_plugins_wait_for() {
    let runtime = Runtime::new();
    let (consumer, _) = probe(
        Manifest::new("consumer")
            .requires::<dyn Alpha>()
            .requires::<dyn Beta>(),
    );
    runtime.add(consumer).unwrap();
    runtime.add(alpha_provider("provider")).unwrap();
    assert_eq!(
        runtime.add(alpha_provider("provider")).unwrap_err(),
        Error::DuplicatePlugin("provider".to_string())
    );

    runtime.start().await.unwrap();
    assert_quiet(&runtime);
    // Nobody provides `Beta`. That is not an error of `start`.
    let consumer = status(&runtime, "consumer");
    assert_eq!(consumer.state, PluginState::Pending);
    assert_eq!(consumer.waiting_for, [ServiceKey::of::<dyn Beta>()]);
    assert_eq!(state(&runtime, "provider"), PluginState::Active);

    runtime.disable("provider").await.unwrap();
    assert_quiet(&runtime);
    assert_eq!(state(&runtime, "provider"), PluginState::Disabled);
    assert_eq!(
        status(&runtime, "consumer").waiting_for,
        [alpha(), ServiceKey::of::<dyn Beta>()]
    );
    // Disabling twice is fine.
    runtime.disable("provider").await.unwrap();

    runtime.enable("provider").await.unwrap();
    assert_quiet(&runtime);
    assert_eq!(state(&runtime, "provider"), PluginState::Active);

    assert_eq!(
        runtime.enable("nobody").await.unwrap_err(),
        Error::UnknownPlugin("nobody".to_string())
    );
    assert_eq!(runtime.start().await.unwrap_err(), Error::AlreadyStarted);
    assert_eq!(
        runtime.add(alpha_provider("late")).unwrap_err(),
        Error::AlreadyStarted
    );
}

/// A transition that has started goes on when the caller of `disable` is dropped.
#[tokio::test]
async fn transition_goes_on_when_the_caller_is_dropped() {
    let gate = Gate::new();
    let runtime = Runtime::new();
    let for_plugin = gate.clone();
    let p = plugin(Manifest::new("p"), move |ctx| {
        let gate = for_plugin.clone();
        async move {
            ctx.effect(async move { gate.wait().await })?;
            Ok(())
        }
    });
    runtime.add(p).unwrap();
    runtime.start().await.unwrap();

    {
        let disable = runtime.disable("p");
        tokio::pin!(disable);
        assert!(futures_util::poll!(&mut disable).is_pending());
    }
    assert_eq!(state(&runtime, "p"), PluginState::Disposing);

    gate.open();
    until("p is disabled", || {
        state(&runtime, "p") == PluginState::Disabled
    })
    .await;
}

/// `shutdown` 照依賴的反向 dispose 全部插件。
#[tokio::test]
async fn shutdown_disposes_consumers_before_providers() {
    let record = Record::default();
    let runtime = Runtime::new();
    let logging = |name: &'static str, manifest: Manifest| {
        let record = record.clone();
        plugin(manifest, move |ctx| {
            let record = record.clone();
            async move {
                if name == "base" {
                    ctx.provide::<dyn Alpha>(Arc::new(Thing(0)))?;
                }
                if name == "middle" {
                    ctx.provide::<dyn Beta>(Arc::new(Thing(0)))?;
                }
                ctx.effect(async move { record.push(name) })?;
                Ok(())
            }
        })
    };
    let base = Manifest::new("base").provides::<dyn Alpha>();
    let middle = Manifest::new("middle")
        .requires::<dyn Alpha>()
        .provides::<dyn Beta>();
    let top = Manifest::new("top").requires::<dyn Beta>();
    runtime.add(logging("base", base)).unwrap();
    runtime.add(logging("top", top)).unwrap();
    runtime.add(logging("middle", middle)).unwrap();
    runtime.start().await.unwrap();
    assert!(
        runtime
            .status()
            .iter()
            .all(|s| s.state == PluginState::Active)
    );

    runtime.shutdown().await;
    assert_eq!(record.entries(), ["top", "middle", "base"]);
    assert!(
        runtime
            .status()
            .iter()
            .all(|s| s.state == PluginState::Disabled)
    );
    assert_eq!(runtime.enable("base").await.unwrap_err(), Error::ShutDown);
}

/// Many callers enable and disable a chain of plugins at the same time, on several
/// threads. Every call returns, and the runtime ends in a consistent state.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_enable_and_disable_settle() {
    let applies = Arc::new(AtomicUsize::new(0));
    let undos = Arc::new(AtomicUsize::new(0));
    let runtime = Runtime::new();
    let counting = |name: &'static str, manifest: Manifest| {
        let (applies, undos) = (applies.clone(), undos.clone());
        plugin(manifest, move |ctx| {
            let (applies, undos) = (applies.clone(), undos.clone());
            async move {
                if name == "base" {
                    ctx.provide::<dyn Alpha>(Arc::new(Thing(0)))?;
                }
                if name == "middle" {
                    ctx.require::<dyn Alpha>()?;
                    ctx.provide::<dyn Beta>(Arc::new(Thing(0)))?;
                }
                applies.fetch_add(1, Ordering::SeqCst);
                ctx.effect(async move {
                    undos.fetch_add(1, Ordering::SeqCst);
                })?;
                tokio::task::yield_now().await;
                Ok(())
            }
        })
    };
    let base = Manifest::new("base").provides::<dyn Alpha>();
    let middle = Manifest::new("middle")
        .requires::<dyn Alpha>()
        .provides::<dyn Beta>();
    let top = Manifest::new("top").requires::<dyn Beta>();
    runtime.add(counting("base", base)).unwrap();
    runtime.add(counting("middle", middle)).unwrap();
    runtime.add(counting("top", top)).unwrap();
    runtime.start().await.unwrap();

    let names = ["base", "middle", "top"];
    let callers: Vec<_> = (0..8usize)
        .map(|caller| {
            let runtime = runtime.clone();
            tokio::spawn(async move {
                for round in 0..200usize {
                    let name = names[(caller + round) % 3];
                    if (caller * 7 + round * 3) % 5 < 2 {
                        runtime.disable(name).await.unwrap();
                    } else {
                        runtime.enable(name).await.unwrap();
                    }
                }
            })
        })
        .collect();
    for caller in callers {
        tokio::time::timeout(std::time::Duration::from_secs(60), caller)
            .await
            .expect("a caller did not return")
            .unwrap();
    }

    for name in names {
        runtime.enable(name).await.unwrap();
    }
    assert_quiet(&runtime);
    assert!(
        runtime
            .status()
            .iter()
            .all(|s| s.state == PluginState::Active)
    );
    // Every `apply` that ran to its effect was undone, except the three that are live.
    assert_eq!(
        applies.load(Ordering::SeqCst),
        undos.load(Ordering::SeqCst) + 3
    );
    runtime.shutdown().await;
    assert_eq!(applies.load(Ordering::SeqCst), undos.load(Ordering::SeqCst));
}

/// The same condition as `apply_is_cancelled_when_its_service_is_withdrawn`, for an
/// `apply` that is in the middle of a poll on another thread. It does not see that it
/// was cancelled. It sees that the Service is gone and returns an error. That must
/// not make it `Failed`.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn apply_that_fails_because_its_service_was_withdrawn_returns_to_pending() {
    let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
    let (proceed_tx, proceed_rx) = std::sync::mpsc::channel::<()>();
    let proceed_rx = Arc::new(std::sync::Mutex::new(proceed_rx));
    let first = Arc::new(AtomicBool::new(true));
    let runtime = Runtime::new();

    runtime.add(alpha_provider("provider")).unwrap();
    let consumer = plugin(
        Manifest::new("consumer").requires::<dyn Alpha>(),
        move |ctx| {
            // Without an `.await`, so this is all one poll.
            if first.swap(false, Ordering::SeqCst) {
                entered_tx.send(()).unwrap();
                proceed_rx.lock().unwrap().recv().unwrap();
            }
            let alpha = ctx.require::<dyn Alpha>().map(|_| ());
            async move { Ok(alpha?) }
        },
    );
    runtime.add(consumer).unwrap();

    let start = tokio::spawn({
        let runtime = runtime.clone();
        async move { runtime.start().await }
    });
    tokio::task::spawn_blocking(move || entered_rx.recv().unwrap())
        .await
        .unwrap();
    let disable = tokio::spawn({
        let runtime = runtime.clone();
        async move { runtime.disable("provider").await }
    });
    until("provider is disposing", || {
        state(&runtime, "provider") == PluginState::Disposing
    })
    .await;
    proceed_tx.send(()).unwrap();

    disable.await.unwrap().unwrap();
    start.await.unwrap().unwrap();
    let consumer = status(&runtime, "consumer");
    assert_eq!(consumer.state, PluginState::Pending);
    assert_eq!(consumer.error, None);

    runtime.enable("provider").await.unwrap();
    assert_eq!(state(&runtime, "consumer"), PluginState::Active);
}

/// Panics on a drop.
struct PanicOnDrop(&'static str);

impl Drop for PanicOnDrop {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            panic!("{}", self.0);
        }
    }
}

impl Alpha for PanicOnDrop {
    fn value(&self) -> u32 {
        0
    }
}

/// A panic in a `Drop` of plugin code does not block the runtime: when a cancelled
/// `apply` is dropped, and when a Service is released.
#[tokio::test]
async fn panic_in_a_drop_does_not_block_the_runtime() {
    let gate = Gate::new();
    let runtime = Runtime::new();
    let provider = plugin(
        Manifest::new("provider").provides::<dyn Alpha>(),
        |ctx| async move {
            ctx.provide::<dyn Alpha>(Arc::new(PanicOnDrop("service drop bug")))?;
            Ok(())
        },
    );
    let for_plugin = gate.clone();
    let waiting = plugin(Manifest::new("waiting"), move |_ctx| {
        let gate = for_plugin.clone();
        async move {
            let _local = PanicOnDrop("apply drop bug");
            gate.wait().await;
            std::mem::forget(_local);
            Ok(())
        }
    });
    runtime.add(provider).unwrap();
    runtime.add(waiting).unwrap();
    let start = tokio::spawn({
        let runtime = runtime.clone();
        async move { runtime.start().await }
    });
    until("waiting is applying", || {
        state(&runtime, "waiting") == PluginState::Applying
    })
    .await;

    let limit = std::time::Duration::from_secs(10);
    tokio::time::timeout(limit, runtime.disable("waiting"))
        .await
        .expect("disable must return")
        .unwrap();
    assert_eq!(state(&runtime, "waiting"), PluginState::Disabled);
    start.await.unwrap().unwrap();

    tokio::time::timeout(limit, runtime.disable("provider"))
        .await
        .expect("disable must return")
        .unwrap();
    assert_eq!(state(&runtime, "provider"), PluginState::Disabled);
    assert_quiet(&runtime);
}

/// A provider goes on only when the Services of its consumers are gone: an object
/// that a consumer provides can hold the Service of the provider.
#[cfg(debug_assertions)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn provider_waits_until_the_services_of_its_consumers_are_released() {
    /// Holds `Alpha`, and takes its time to go away.
    struct Holder(Arc<dyn Alpha>, Record);

    impl Beta for Holder {}

    impl Drop for Holder {
        fn drop(&mut self) {
            std::thread::sleep(std::time::Duration::from_millis(200));
            self.1
                .push(format!("holder dropped with alpha {}", self.0.value()));
        }
    }

    let record = Record::default();
    let runtime = Runtime::new();
    let for_provider = record.clone();
    let provider = plugin(
        Manifest::new("provider").provides::<dyn Alpha>(),
        move |ctx| {
            let record = for_provider.clone();
            async move {
                ctx.provide::<dyn Alpha>(Arc::new(Thing(7)))?;
                ctx.effect(async move { record.push("provider effect") })?;
                Ok(())
            }
        },
    );
    let for_holder = record.clone();
    let holder = Manifest::new("holder")
        .requires::<dyn Alpha>()
        .provides::<dyn Beta>();
    let holder = plugin(holder, move |ctx| {
        let record = for_holder.clone();
        async move {
            let alpha = ctx.require::<dyn Alpha>()?;
            ctx.provide::<dyn Beta>(Arc::new(Holder(alpha, record)))?;
            Ok(())
        }
    });
    // A second consumer, whose end wakes the provider while the holder is released.
    let (other, _) = probe(Manifest::new("other").requires::<dyn Alpha>());
    runtime.add(provider).unwrap();
    runtime.add(holder).unwrap();
    runtime.add(other).unwrap();
    runtime.start().await.unwrap();

    runtime.disable("provider").await.unwrap();
    assert_eq!(
        record.entries(),
        ["holder dropped with alpha 7", "provider effect"]
    );
}

/// A plugin hears that it stops before its consumers end.
#[tokio::test]
async fn the_stop_token_comes_before_the_end_of_the_consumers() {
    let tokens = Arc::new(std::sync::Mutex::new(None));
    let runtime = Runtime::new();
    let for_provider = tokens.clone();
    let provider = plugin(
        Manifest::new("provider").provides::<dyn Alpha>(),
        move |ctx| {
            let tokens = for_provider.clone();
            async move {
                ctx.provide::<dyn Alpha>(Arc::new(Thing(7)))?;
                *tokens.lock().unwrap() = Some((ctx.stop_token(), ctx.cancel_token()));
                Ok(())
            }
        },
    );
    let record = Record::default();
    let for_consumer = record.clone();
    let consumer = plugin(
        Manifest::new("consumer").requires::<dyn Alpha>(),
        move |ctx| {
            let (tokens, record) = (tokens.clone(), for_consumer.clone());
            async move {
                ctx.effect(async move {
                    let tokens = tokens.lock().unwrap();
                    let (stop, cancel) = tokens.as_ref().unwrap();
                    let seen = (stop.is_cancelled(), cancel.is_cancelled());
                    record.push(format!("{seen:?}"));
                })?;
                Ok(())
            }
        },
    );
    runtime.add(provider).unwrap();
    runtime.add(consumer).unwrap();
    runtime.start().await.unwrap();
    runtime.disable("provider").await.unwrap();
    assert_eq!(record.entries(), ["(true, false)"]);
}
