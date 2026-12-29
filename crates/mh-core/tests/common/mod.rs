//! Helpers for the tests of `mh-core`.

#![allow(dead_code)]

use std::cell::RefCell;
use std::fmt::{self, Write as _};
use std::future::Future;
use std::sync::{Arc, Mutex, Once};

use mh_core::{Context, Manifest, Plugin, PluginState, PluginStatus, Runtime, async_trait};
use tokio::sync::watch;
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::SubscriberExt as _;

/// Two contracts and one type that implements both.
pub trait Alpha: Send + Sync {
    fn value(&self) -> u32;
}

pub trait Beta: Send + Sync {}

pub struct Thing(pub u32);

impl Alpha for Thing {
    fn value(&self) -> u32 {
        self.0
    }
}

impl Beta for Thing {}

struct FnPlugin<F> {
    manifest: Manifest,
    apply: F,
}

#[async_trait]
impl<F, Fut> Plugin for FnPlugin<F>
where
    F: Fn(Context) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = anyhow::Result<()>> + Send + 'static,
{
    fn manifest(&self) -> Manifest {
        self.manifest.clone()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        (self.apply)(ctx).await
    }
}

/// A plugin whose `apply` is the given function.
pub fn plugin<F, Fut>(manifest: Manifest, apply: F) -> Arc<dyn Plugin>
where
    F: Fn(Context) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = anyhow::Result<()>> + Send + 'static,
{
    Arc::new(FnPlugin { manifest, apply })
}

/// The context of a [`probe`] plugin.
#[derive(Clone, Default)]
pub struct ContextCell(Arc<Mutex<Option<Context>>>);

impl ContextCell {
    /// The context of the last `apply`.
    pub fn get(&self) -> Context {
        let context = self.0.lock().unwrap().clone();
        context.expect("the probe plugin has not been applied")
    }
}

/// A plugin that does nothing but give its context to the test.
pub fn probe(manifest: Manifest) -> (Arc<dyn Plugin>, ContextCell) {
    let cell = ContextCell::default();
    let for_plugin = cell.clone();
    let plugin = plugin(manifest, move |ctx| {
        *for_plugin.0.lock().unwrap() = Some(ctx);
        async { Ok(()) }
    });
    (plugin, cell)
}

/// A list of things that happened, in order.
#[derive(Clone, Default)]
pub struct Record(Arc<Mutex<Vec<String>>>);

impl Record {
    pub fn push(&self, entry: impl Into<String>) {
        self.0.lock().unwrap().push(entry.into());
    }

    pub fn entries(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }

    /// How many entries are equal to `entry`.
    pub fn count(&self, entry: &str) -> usize {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|e| *e == entry)
            .count()
    }

    /// Whether an entry contains `text`.
    pub fn any_contains(&self, text: &str) -> bool {
        self.0.lock().unwrap().iter().any(|e| e.contains(text))
    }
}

/// Something that code can wait for until the test opens it.
#[derive(Clone)]
pub struct Gate(watch::Sender<bool>);

impl Gate {
    pub fn new() -> Self {
        Self(watch::Sender::new(false))
    }

    pub fn open(&self) {
        self.0.send_replace(true);
    }

    pub async fn wait(&self) {
        let mut open = self.0.subscribe();
        let _ = open.wait_for(|open| *open).await;
    }
}

pub fn status(runtime: &Runtime, name: &str) -> PluginStatus {
    let all = runtime.status();
    let found = all.into_iter().find(|status| status.name == name);
    found.unwrap_or_else(|| panic!("no plugin named {name}"))
}

pub fn state(runtime: &Runtime, name: &str) -> PluginState {
    status(runtime, name).state
}

/// Lets the other tasks run until `condition` holds. This does not move a paused
/// clock.
pub async fn until(what: &str, condition: impl Fn() -> bool) {
    for _ in 0..100_000 {
        if condition() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("this did not happen: {what}");
}

/// Lets the other tasks run for a while, to show that something does not happen.
pub async fn settle() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
}

thread_local! {
    /// Where the log of this thread goes, while a test captures it.
    static CAPTURED: RefCell<Option<Record>> = const { RefCell::new(None) };
}

struct Capture;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Capture {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        struct Text(String);

        impl Visit for Text {
            fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
                let _ = write!(self.0, "{}={value:?} ", field.name());
            }
        }

        CAPTURED.with_borrow(|captured| {
            if let Some(record) = captured {
                let mut text = Text(String::new());
                event.record(&mut text);
                record.push(text.0);
            }
        });
    }
}

/// Stops the capture of the log when it is dropped.
pub struct CaptureGuard;

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        CAPTURED.set(None);
    }
}

/// Collects the log of the current thread while the returned guard lives. Use it in
/// tests on the current-thread runtime, where all tasks run on the thread of the test.
///
/// The subscriber is one for the whole process and each thread has its own record. A
/// subscriber per thread loses events: `tracing` remembers for each log statement
/// whether anyone listens, and it can decide that on a thread of another test.
pub fn capture_logs() -> (Record, CaptureGuard) {
    static SUBSCRIBER: Once = Once::new();
    SUBSCRIBER.call_once(|| {
        let subscriber = tracing_subscriber::registry().with(Capture);
        tracing::subscriber::set_global_default(subscriber).expect("no other global subscriber");
    });
    let record = Record::default();
    CAPTURED.set(Some(record.clone()));
    (record, CaptureGuard)
}
