//! Events. Each test names the completion condition of `plans/milestones.md` step 1
//! that it covers.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{Gate, Record, capture_logs, plugin, probe, state, until};
use mh_core::{
    Context, Event, HandlerOpts, Intercept, Interception, Manifest, Notification, PluginState,
    RejectCause, Rejected, Runtime,
};
use tokio::time::Instant;

/// An interception. Handlers add their label to the trail.
#[derive(Debug, Default, PartialEq)]
struct Check {
    trail: Vec<&'static str>,
}

impl Event for Check {
    const NAME: &'static str = "test.check";
    type Mode = Interception;
}

/// A notification.
struct Ping(u32);

impl Event for Ping {
    const NAME: &'static str = "test.ping";
    type Mode = Notification;
}

/// Adds a handler for `Check` that puts `label` on the trail.
fn trail(ctx: &Context, opts: HandlerOpts, label: &'static str) {
    ctx.on_with::<Check>(opts, move |mut event: Check| async move {
        event.trail.push(label);
        Ok(Intercept::Continue(event))
    })
    .unwrap();
}

/// Adds a handler for `Ping` that records `label`.
fn note(ctx: &Context, record: &Record, label: &'static str) {
    let record = record.clone();
    ctx.on::<Ping>(move |_event: Arc<Ping>| {
        record.push(label);
        async { Ok(()) }
    })
    .unwrap();
}

fn priority(priority: i32) -> HandlerOpts {
    HandlerOpts {
        priority,
        ..Default::default()
    }
}

fn timeout(timeout: Duration) -> HandlerOpts {
    HandlerOpts {
        timeout: Some(timeout),
        ..Default::default()
    }
}

/// A runtime with a probe plugin named `sender`, already started.
async fn with_sender(plugins: Vec<Arc<dyn mh_core::Plugin>>) -> (Runtime, Context) {
    let runtime = Runtime::new();
    let (sender, cell) = probe(Manifest::new("sender"));
    runtime.add(sender).unwrap();
    for plugin in plugins {
        runtime.add(plugin).unwrap();
    }
    runtime.start().await.unwrap();
    (runtime, cell.get())
}

/// Handler 照優先權、名稱、註冊順序執行。
#[tokio::test]
async fn handlers_run_by_priority_then_name_then_registration() {
    let b = plugin(Manifest::new("b"), |ctx| async move {
        trail(&ctx, priority(0), "b");
        trail(&ctx, priority(-10), "b early");
        Ok(())
    });
    let a = plugin(Manifest::new("a"), |ctx| async move {
        trail(&ctx, priority(5), "a late");
        trail(&ctx, priority(0), "a first");
        trail(&ctx, priority(0), "a second");
        let kid = ctx.child("kid")?;
        trail(&kid, priority(0), "a/kid");
        kid.activate()?;
        Ok(())
    });
    // `b` is added first, so it starts first. The order must not follow that.
    let (_runtime, sender) = with_sender(vec![b, a]).await;

    let event = sender.emit(Check::default()).await.unwrap();
    assert_eq!(
        event.trail,
        ["b early", "a first", "a second", "a/kid", "b", "a late"]
    );
}

/// 攔截事件被拒絕後，後面的 handler 不執行。
#[tokio::test]
async fn rejection_stops_the_later_handlers() {
    let guard = plugin(Manifest::new("guard"), |ctx| async move {
        trail(&ctx, priority(-1), "before");
        ctx.on::<Check>(|_event: Check| async {
            Ok(Intercept::Reject("not allowed".to_string()))
        })?;
        ctx.on::<Check>(|_event: Check| async { panic!("this handler must not run") })?;
        Ok(())
    });
    let (_runtime, sender) = with_sender(vec![guard]).await;

    let rejected = sender.emit(Check::default()).await.unwrap_err();
    assert_eq!(
        rejected,
        Rejected {
            by: "guard".to_string(),
            cause: RejectCause::Handler("not allowed".to_string()),
        }
    );
}

/// handler 出錯或逾時視為拒絕；`Rejected` 的原因分得出 handler 拒絕、出錯、逾時、
/// scope 結束四種。（「handler 拒絕」在上一個測試。）
#[tokio::test(start_paused = true)]
async fn error_timeout_and_dispose_are_rejections_with_their_own_cause() {
    let gate = Gate::new();
    let failing = plugin(Manifest::new("failing"), |ctx| async move {
        ctx.on::<Check>(|_event: Check| async { anyhow::bail!("disk is full") })?;
        Ok(())
    });
    let (runtime, sender) = with_sender(vec![failing]).await;
    let rejected = sender.emit(Check::default()).await.unwrap_err();
    assert_eq!(rejected.by, "failing");
    assert_eq!(
        rejected.cause,
        RejectCause::Error("disk is full".to_string())
    );
    runtime.shutdown().await;

    let panicking = plugin(Manifest::new("panicking"), |ctx| async move {
        ctx.on::<Check>(|_event: Check| async { panic!("handler bug") })?;
        Ok(())
    });
    let (runtime, sender) = with_sender(vec![panicking]).await;
    let rejected = sender.emit(Check::default()).await.unwrap_err();
    assert!(
        matches!(&rejected.cause, RejectCause::Error(error) if error.contains("handler bug")),
        "{rejected:?}"
    );
    runtime.shutdown().await;

    let slow = plugin(Manifest::new("slow"), |ctx| async move {
        ctx.on_with::<Check>(timeout(Duration::from_secs(2)), |_event: Check| async {
            std::future::pending().await
        })?;
        Ok(())
    });
    let (runtime, sender) = with_sender(vec![slow]).await;
    let start = Instant::now();
    let rejected = sender.emit(Check::default()).await.unwrap_err();
    assert_eq!(rejected.cause, RejectCause::Timeout);
    assert_eq!(start.elapsed(), Duration::from_secs(2));
    runtime.shutdown().await;

    // Dispose 時執行中的攔截 handler 被取消，`emit` 得到拒絕。
    let dropped = Arc::new(Record::default());
    let (for_plugin, for_gate) = (dropped.clone(), gate.clone());
    let leaving = plugin(Manifest::new("leaving"), move |ctx| {
        let (dropped, gate) = (for_plugin.clone(), for_gate.clone());
        async move {
            ctx.on::<Check>(move |event: Check| {
                let (dropped, gate) = (dropped.clone(), gate.clone());
                async move {
                    let _guard = DropNote(dropped, "handler dropped");
                    gate.open();
                    std::future::pending::<()>().await;
                    Ok(Intercept::Continue(event))
                }
            })?;
            Ok(())
        }
    });
    let (runtime, sender) = with_sender(vec![leaving]).await;
    let emit = tokio::spawn(async move { sender.emit(Check::default()).await });
    gate.wait().await;
    runtime.disable("leaving").await.unwrap();
    // The handler was cancelled before `disable` returned.
    assert_eq!(dropped.entries(), ["handler dropped"]);
    let rejected = emit.await.unwrap().unwrap_err();
    assert_eq!(
        rejected,
        Rejected {
            by: "leaving".to_string(),
            cause: RejectCause::Disposed,
        }
    );
}

struct DropNote(Arc<Record>, &'static str);

impl Drop for DropNote {
    fn drop(&mut self) {
        self.0.push(self.1);
    }
}

/// An interception has no time limit by default: a handler can wait for the user.
#[tokio::test(start_paused = true)]
async fn interception_has_no_default_time_limit() {
    let patient = plugin(Manifest::new("patient"), |ctx| async move {
        ctx.on::<Check>(|mut event: Check| async move {
            tokio::time::sleep(Duration::from_secs(3600)).await;
            event.trail.push("approved");
            Ok(Intercept::Continue(event))
        })?;
        Ok(())
    });
    let (_runtime, sender) = with_sender(vec![patient]).await;
    let event = sender.emit(Check::default()).await.unwrap();
    assert_eq!(event.trail, ["approved"]);
}

/// 通知事件的 handler 超過預設時限時只記 log，後面的 handler 照常執行。
#[tokio::test(start_paused = true)]
async fn slow_notification_handler_is_logged_and_the_rest_still_run() {
    let (logs, _guard) = capture_logs();
    let record = Record::default();
    let for_plugin = record.clone();
    let listener = plugin(Manifest::new("listener"), move |ctx| {
        let record = for_plugin.clone();
        async move {
            ctx.on::<Ping>(|_event: Arc<Ping>| async { std::future::pending().await })?;
            ctx.on::<Ping>(|_event: Arc<Ping>| async { anyhow::bail!("could not draw") })?;
            ctx.on::<Ping>(|_event: Arc<Ping>| async { panic!("listener bug") })?;
            note(&ctx, &record, "last");
            Ok(())
        }
    });
    let (_runtime, sender) = with_sender(vec![listener]).await;

    let start = Instant::now();
    sender.emit(Ping(1)).await;
    // The default limit of a notification handler.
    assert_eq!(start.elapsed(), Duration::from_secs(5));
    assert_eq!(record.entries(), ["last"]);
    assert!(logs.any_contains("a notification handler took too long"));
    assert!(logs.any_contains("could not draw"));
    assert!(logs.any_contains("listener bug"));
}

/// `apply` 成功之前，`on` 登記的 handler 收不到事件。
#[tokio::test]
async fn handlers_get_no_events_before_apply_succeeds() {
    let record = Record::default();
    let gate = Gate::new();
    let runtime = Runtime::new();
    let (sender, cell) = probe(Manifest::new("sender"));
    let (for_plugin, for_gate) = (record.clone(), gate.clone());
    let listener = plugin(Manifest::new("listener"), move |ctx| {
        let (record, gate) = (for_plugin.clone(), for_gate.clone());
        async move {
            note(&ctx, &record, "heard");
            // Not even its own events.
            ctx.emit(Ping(0)).await;
            gate.wait().await;
            Ok(())
        }
    });
    runtime.add(sender).unwrap();
    runtime.add(listener).unwrap();
    let start = tokio::spawn({
        let runtime = runtime.clone();
        async move { runtime.start().await }
    });
    until("sender is active", || {
        state(&runtime, "sender") == PluginState::Active
    })
    .await;
    let sender = cell.get();

    sender.emit(Ping(1)).await;
    assert!(record.entries().is_empty());

    gate.open();
    start.await.unwrap().unwrap();
    sender.emit(Ping(2)).await;
    assert_eq!(record.entries(), ["heard"]);
}

/// 子 scope 在 `activate` 之前，`on` 登記的 handler 收不到事件；父 scope 已經 Active 時
/// 也一樣。
#[tokio::test]
async fn child_handlers_get_no_events_before_activate() {
    let record = Record::default();
    let (runtime, sender) = with_sender(vec![]).await;
    assert_eq!(state(&runtime, "sender"), PluginState::Active);

    let kid = sender.child("kid").unwrap();
    note(&kid, &record, "kid");
    sender.emit(Ping(1)).await;
    assert!(record.entries().is_empty());

    kid.activate().unwrap();
    sender.emit(Ping(2)).await;
    assert_eq!(record.entries(), ["kid"]);
}

/// An activated child waits for its parent: its handlers start when `apply` of the
/// plugin has succeeded.
#[tokio::test]
async fn activated_child_waits_for_its_parent() {
    let record = Record::default();
    let for_plugin = record.clone();
    let host = plugin(Manifest::new("host"), move |ctx| {
        let record = for_plugin.clone();
        async move {
            let kid = ctx.child("kid")?;
            note(&kid, &record, "kid");
            kid.activate()?;
            ctx.emit(Ping(1)).await;
            record.push("apply done");
            Ok(())
        }
    });
    let (_runtime, sender) = with_sender(vec![host]).await;
    sender.emit(Ping(2)).await;
    assert_eq!(record.entries(), ["apply done", "kid"]);
}

/// `emit` 進行中才生效的 handler 不會被這次 `emit` 呼叫。
#[tokio::test]
async fn handler_that_starts_during_an_emit_is_not_called_by_it() {
    let record = Record::default();
    let for_plugin = record.clone();
    let host = plugin(Manifest::new("host"), move |ctx| {
        let record = for_plugin.clone();
        async move {
            // `host/kid` sorts after `host`, so it would be called later in the same
            // emit if it counted.
            let kid = ctx.child("kid")?;
            note(&kid, &record, "kid");
            let first = record.clone();
            ctx.on::<Ping>(move |_event: Arc<Ping>| {
                first.push("host");
                let activated = kid.activate();
                async move { Ok(activated?) }
            })?;
            Ok(())
        }
    });
    let (_runtime, sender) = with_sender(vec![host]).await;

    sender.emit(Ping(1)).await;
    assert_eq!(record.entries(), ["host"]);
    sender.emit(Ping(2)).await;
    assert_eq!(record.entries(), ["host", "host", "kid"]);
}

/// handler 裡再 `emit` 同一種事件不會卡死。
#[tokio::test]
async fn handler_can_emit_the_same_event() {
    let record = Record::default();
    let for_plugin = record.clone();
    let echo = plugin(Manifest::new("echo"), move |ctx| {
        let record = for_plugin.clone();
        async move {
            let sender = ctx.clone();
            ctx.on::<Ping>(move |event: Arc<Ping>| {
                let (record, sender) = (record.clone(), sender.clone());
                async move {
                    record.push(format!("ping {}", event.0));
                    if event.0 > 0 {
                        sender.emit(Ping(event.0 - 1)).await;
                    }
                    record.push(format!("done {}", event.0));
                    Ok(())
                }
            })?;
            Ok(())
        }
    });
    let (_runtime, sender) = with_sender(vec![echo]).await;

    tokio::time::timeout(Duration::from_secs(10), sender.emit(Ping(2)))
        .await
        .expect("the nested emit must not block");
    assert_eq!(
        record.entries(),
        ["ping 2", "ping 1", "ping 0", "done 0", "done 1", "done 2"]
    );
}

/// 輪到某個 handler 時它的 scope 已經結束，就跳過它。
#[tokio::test]
async fn handler_whose_scope_ended_during_the_emit_is_skipped() {
    let record = Record::default();
    let entered = Gate::new();
    let proceed = Gate::new();
    let (for_entered, for_proceed) = (entered.clone(), proceed.clone());
    let first = plugin(Manifest::new("a-first"), move |ctx| {
        let (entered, proceed) = (for_entered.clone(), for_proceed.clone());
        async move {
            ctx.on::<Check>(move |mut event: Check| {
                let (entered, proceed) = (entered.clone(), proceed.clone());
                async move {
                    entered.open();
                    proceed.wait().await;
                    event.trail.push("a-first");
                    Ok(Intercept::Continue(event))
                }
            })?;
            Ok(())
        }
    });
    let second = plugin(Manifest::new("b-second"), |ctx| async move {
        trail(&ctx, priority(0), "b-second");
        Ok(())
    });
    let (runtime, sender) = with_sender(vec![first, second]).await;

    let for_emit = sender.clone();
    let emit = tokio::spawn(async move { for_emit.emit(Check::default()).await });
    entered.wait().await;
    runtime.disable("b-second").await.unwrap();
    proceed.open();
    assert_eq!(emit.await.unwrap().unwrap().trail, ["a-first"]);
    drop(record);
}

/// After the scope has ended, `emit` sends nothing, and the other methods return
/// errors.
#[tokio::test]
async fn context_of_an_ended_scope_returns_errors() {
    let record = Record::default();
    let for_plugin = record.clone();
    let listener = plugin(Manifest::new("listener"), move |ctx| {
        let record = for_plugin.clone();
        async move {
            note(&ctx, &record, "heard");
            Ok(())
        }
    });
    let (runtime, sender) = with_sender(vec![listener]).await;
    runtime.disable("sender").await.unwrap();

    sender.emit(Ping(1)).await;
    assert!(record.entries().is_empty());
    let rejected = sender.emit(Check::default()).await.unwrap_err();
    assert_eq!(
        rejected,
        Rejected {
            by: "sender".to_string(),
            cause: RejectCause::Disposed,
        }
    );
    let closed = mh_core::Error::ScopeClosed("sender".to_string());
    assert_eq!(sender.effect(async {}).unwrap_err(), closed);
    assert_eq!(sender.spawn(async {}).unwrap_err(), closed);
    assert_eq!(sender.child("kid").unwrap_err(), closed);
    assert_eq!(
        sender
            .on::<Ping>(|_event: Arc<Ping>| async { Ok(()) })
            .unwrap_err(),
        closed
    );
    assert_eq!(
        sender.callback(|(): ()| async {}).call(()).await,
        Err(mh_core::Gone)
    );
}

/// Runs a future to its end on this thread, without tokio.
fn block_on_plain_thread<T>(future: impl std::future::Future<Output = T>) -> T {
    struct Unpark(std::thread::Thread);

    impl std::task::Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }

    let waker = Arc::new(Unpark(std::thread::current())).into();
    let mut context = std::task::Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        if let std::task::Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
        std::thread::park();
    }
}

/// `emit` works from a thread that is not on the tokio runtime, for example the UI
/// thread. The time limits of the handlers still hold there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn emit_works_outside_the_tokio_runtime() {
    let record = Record::default();
    let for_plugin = record.clone();
    let listener = plugin(Manifest::new("listener"), move |ctx| {
        let record = for_plugin.clone();
        async move {
            let short = timeout(Duration::from_millis(50));
            ctx.on_with::<Ping>(short.clone(), |_event: Arc<Ping>| async {
                std::future::pending().await
            })?;
            note(&ctx, &record, "heard");
            ctx.on_with::<Check>(short, |_event: Check| async {
                std::future::pending().await
            })?;
            Ok(())
        }
    });
    let (_runtime, sender) = with_sender(vec![listener]).await;

    let cause = std::thread::spawn(move || {
        block_on_plain_thread(sender.emit(Ping(1)));
        let rejected = block_on_plain_thread(sender.emit(Check::default()));
        rejected.unwrap_err().cause
    })
    .join()
    .unwrap();
    assert_eq!(record.entries(), ["heard"]);
    assert_eq!(cause, RejectCause::Timeout);
}
