//! Tasks, child scopes and callbacks. Each test names the completion condition of
//! `plans/milestones.md` step 1 that it covers.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{Alpha, Gate, Record, Thing, plugin, probe, state};
use mh_core::{Callback, Context, Error, Gone, Limits, Manifest, PluginState, Runtime};
use tokio::time::Instant;

/// Records `label` when it is dropped.
struct DropNote(Record, &'static str);

impl Drop for DropNote {
    fn drop(&mut self) {
        self.0.push(self.1);
    }
}

/// Starts a task that never ends by itself and records when it is dropped.
fn endless_task(ctx: &Context, record: &Record, label: &'static str) {
    let note = DropNote(record.clone(), label);
    ctx.spawn(async move {
        let _note = note;
        std::future::pending::<()>().await;
    })
    .unwrap();
}

async fn started(plugins: Vec<Arc<dyn mh_core::Plugin>>) -> Runtime {
    let runtime = Runtime::new();
    for plugin in plugins {
        runtime.add(plugin).unwrap();
    }
    runtime.start().await.unwrap();
    runtime
}

/// dispose 時 `spawn` 的 task 被取消。
#[tokio::test(start_paused = true)]
async fn dispose_cancels_spawned_tasks() {
    let record = Record::default();
    let for_plugin = record.clone();
    let worker = plugin(Manifest::new("worker"), move |ctx| {
        let record = for_plugin.clone();
        async move {
            endless_task(&ctx, &record, "task dropped");
            let undo = record.clone();
            ctx.effect(async move { undo.push("effect") })?;
            Ok(())
        }
    });
    let runtime = started(vec![worker]).await;
    assert!(record.entries().is_empty());

    runtime.disable("worker").await.unwrap();
    // The task is gone before the effects run.
    assert_eq!(record.entries(), ["task dropped", "effect"]);
    assert_eq!(state(&runtime, "worker"), PluginState::Disabled);
}

/// Task 收到 cancellation token 後能在寬限時間內收尾，超過才被 abort。
#[tokio::test(start_paused = true)]
async fn tasks_get_a_grace_time_and_are_aborted_after_it() {
    let record = Record::default();
    let for_plugin = record.clone();
    let worker = plugin(Manifest::new("worker"), move |ctx| {
        let record = for_plugin.clone();
        async move {
            // This task sees the token and needs half a second to finish its work.
            let token = ctx.cancel_token();
            let tidy = record.clone();
            ctx.spawn(async move {
                token.cancelled().await;
                tokio::time::sleep(Duration::from_millis(500)).await;
                tidy.push("tidy task finished");
            })?;
            // This task ignores the token.
            endless_task(&ctx, &record, "stubborn task aborted");
            Ok(())
        }
    });
    let runtime = started(vec![worker]).await;

    let start = Instant::now();
    runtime.disable("worker").await.unwrap();
    assert_eq!(
        record.entries(),
        ["tidy task finished", "stubborn task aborted"]
    );
    // The stubborn task was aborted when the grace time of 1 second was over.
    assert_eq!(start.elapsed(), Limits::default().task_grace);
    assert_eq!(state(&runtime, "worker"), PluginState::Disabled);
}

/// 子 scope 可以單獨 dispose。
#[tokio::test(start_paused = true)]
async fn child_scope_can_be_disposed_alone() {
    let record = Record::default();
    let (host, cell) = probe(Manifest::new("host"));
    let runtime = started(vec![host]).await;
    let ctx = cell.get();

    endless_task(&ctx, &record, "parent task dropped");
    let one = ctx.child("one").unwrap();
    let two = ctx.child("two").unwrap();
    assert_eq!(one.path(), "host/one");
    for (kid, task, effect) in [
        (&one, "one task dropped", "one effect"),
        (&two, "two task dropped", "two effect"),
    ] {
        endless_task(kid, &record, task);
        let undo = record.clone();
        kid.effect(async move { undo.push(effect) }).unwrap();
    }
    assert_eq!(
        ctx.child("one").unwrap_err(),
        Error::DuplicateChild {
            scope: "host".to_string(),
            name: "one".to_string(),
        }
    );

    one.dispose().await.unwrap();
    assert_eq!(record.entries(), ["one task dropped", "one effect"]);
    assert_eq!(
        one.spawn(async {}).unwrap_err(),
        Error::ScopeClosed("host/one".to_string())
    );
    assert_eq!(state(&runtime, "host"), PluginState::Active);
    // The name is free again.
    ctx.child("one").unwrap();

    // The rest ends with the plugin: children first, newest first.
    runtime.disable("host").await.unwrap();
    assert_eq!(
        record.entries(),
        [
            "one task dropped",
            "one effect",
            "two task dropped",
            "two effect",
            "parent task dropped",
        ]
    );
}

/// 子 scope 呼叫 `provide` 回傳錯誤。
#[tokio::test]
async fn child_scope_cannot_provide() {
    let result = Arc::new(Mutex::new(None));
    let for_plugin = result.clone();
    let host = plugin(Manifest::new("host").provides::<dyn Alpha>(), move |ctx| {
        let result = for_plugin.clone();
        async move {
            let kid = ctx.child("kid")?;
            *result.lock().unwrap() = Some(kid.provide::<dyn Alpha>(Arc::new(Thing(1))));
            ctx.provide::<dyn Alpha>(Arc::new(Thing(2)))?;
            Ok(())
        }
    });
    let runtime = started(vec![host]).await;
    assert_eq!(state(&runtime, "host"), PluginState::Active);
    assert_eq!(
        result.lock().unwrap().take(),
        Some(Err(Error::ProvideInChild("host/kid".to_string())))
    );
}

/// A child can require what the manifest of its plugin lists. `activate` and
/// `dispose` are only for child scopes.
#[tokio::test]
async fn child_scope_requires_like_its_plugin() {
    let provider = plugin(
        Manifest::new("provider").provides::<dyn Alpha>(),
        |ctx| async move {
            ctx.provide::<dyn Alpha>(Arc::new(Thing(9)))?;
            Ok(())
        },
    );
    let (host, cell) = probe(Manifest::new("host").requires::<dyn Alpha>());
    let _runtime = started(vec![provider, host]).await;
    let ctx = cell.get();

    let kid = ctx.child("kid").unwrap();
    assert_eq!(kid.require::<dyn Alpha>().unwrap().value(), 9);
    assert!(matches!(ctx.child("a/b"), Err(Error::InvalidName(_))));
    assert_eq!(
        ctx.activate().unwrap_err(),
        Error::NotChildScope("host".to_string())
    );
    assert_eq!(
        ctx.dispose().await.unwrap_err(),
        Error::NotChildScope("host".to_string())
    );
}

type Slot = Arc<Mutex<Option<Callback<u32, u32>>>>;

/// A plugin named `tool` that hands out a callback. The callback adds one, but for the
/// argument 0 it first waits for the gate.
fn tool(slot: &Slot, entered: &Gate, gate: &Gate, record: &Record) -> Arc<dyn mh_core::Plugin> {
    let (slot, entered, gate, record) =
        (slot.clone(), entered.clone(), gate.clone(), record.clone());
    plugin(Manifest::new("tool"), move |ctx| {
        let (slot, entered, gate, record) =
            (slot.clone(), entered.clone(), gate.clone(), record.clone());
        async move {
            let owned = Arc::new(DropNote(record.clone(), "function dropped"));
            let callback = ctx.callback(move |number: u32| {
                let (entered, gate, record, owned) =
                    (entered.clone(), gate.clone(), record.clone(), owned.clone());
                async move {
                    let _owned = owned;
                    if number == 0 {
                        let _note = DropNote(record, "call dropped");
                        entered.open();
                        gate.wait().await;
                    }
                    number + 1
                }
            });
            // A callback works at once, before `apply` has returned.
            assert_eq!(callback.call(1).await, Ok(2));
            *slot.lock().unwrap() = Some(callback);
            Ok(())
        }
    })
}

/// Dispose 時別的插件正在執行的 `Callback` 被取消並得到錯誤；之後的呼叫直接回傳錯誤。
#[tokio::test]
async fn dispose_cancels_running_callbacks_and_later_calls_fail() {
    let record = Record::default();
    let (slot, entered, gate) = (Slot::default(), Gate::new(), Gate::new());
    let runtime = started(vec![tool(&slot, &entered, &gate, &record)]).await;
    let callback = slot.lock().unwrap().clone().unwrap();
    assert_eq!(callback.call(41).await, Ok(42));

    let running = tokio::spawn({
        let callback = callback.clone();
        async move { callback.call(0).await }
    });
    entered.wait().await;
    runtime.disable("tool").await.unwrap();

    // The running call and the function are gone when `disable` returns, although the
    // test still holds the callback.
    assert_eq!(record.entries(), ["call dropped", "function dropped"]);
    assert_eq!(running.await.unwrap(), Err(Gone));
    assert_eq!(callback.call(41).await, Err(Gone));
}

/// Dropping the future of a call cancels the call.
#[tokio::test]
async fn dropping_the_caller_cancels_the_call() {
    let record = Record::default();
    let (slot, entered, gate) = (Slot::default(), Gate::new(), Gate::new());
    let _runtime = started(vec![tool(&slot, &entered, &gate, &record)]).await;
    let callback = slot.lock().unwrap().clone().unwrap();

    let running = tokio::spawn({
        let callback = callback.clone();
        async move { callback.call(0).await }
    });
    entered.wait().await;
    running.abort();
    common::until("the call is dropped", || record.count("call dropped") == 1).await;
    // The scope lives on.
    assert_eq!(callback.call(1).await, Ok(2));
}

/// The scope drops the function when the last handle to the callback is dropped.
#[tokio::test]
async fn function_is_dropped_with_the_last_callback() {
    let record = Record::default();
    let (host, cell) = probe(Manifest::new("host"));
    let _runtime = started(vec![host]).await;
    let ctx = cell.get();

    let note = DropNote(record.clone(), "function dropped");
    let callback: Callback<(), ()> = ctx.callback(move |()| {
        let _keep = &note;
        async {}
    });
    let copy = callback.clone();
    drop(callback);
    assert!(record.entries().is_empty());
    drop(copy);
    assert_eq!(record.entries(), ["function dropped"]);
}
