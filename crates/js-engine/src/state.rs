use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use crate::{Limits, StopReason};

/// What the thread of the program and the host both see, without a message.
///
/// The host alone decides about the end. Once the program is stopped it stays stopped:
/// no JavaScript runs any more, and nothing that it still says counts.
pub struct Shared {
    limits: Limits,
    /// The clock of `busy_since`.
    start: Instant,
    /// When the JavaScript that runs now began, in nanoseconds since `start`. 0 means
    /// that nothing runs.
    busy_since: AtomicU64,
    /// The same for the watchdog, which waits for it.
    busy: watch::Sender<Option<Instant>>,
    must_stop: AtomicBool,
    memory_is_full: AtomicBool,
    reason: OnceLock<StopReason>,
    /// Set as soon as nobody has to wait for the program any more.
    stopped: watch::Sender<Option<StopReason>>,
    /// The thread has ended and its memory is free.
    ended: watch::Sender<bool>,
}

impl Shared {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            start: Instant::now(),
            busy_since: AtomicU64::new(0),
            busy: watch::Sender::new(None),
            must_stop: AtomicBool::new(false),
            memory_is_full: AtomicBool::new(false),
            reason: OnceLock::new(),
            stopped: watch::Sender::new(None),
            ended: watch::Sender::new(false),
        }
    }

    fn now(&self) -> u64 {
        // Never 0, because that means "nothing runs".
        self.start.elapsed().as_nanos() as u64 + 1
    }

    /// The thread enters JavaScript.
    pub fn enter(&self) {
        self.busy_since.store(self.now(), Relaxed);
        self.busy.send_replace(Some(Instant::now()));
    }

    /// The thread is back. Returns whether it may go on.
    pub fn leave(&self) -> bool {
        // While the time still counts: work that took too long ends the program also
        // when the engine never asked [`Self::must_interrupt`].
        let may_go_on = !self.must_interrupt();
        self.busy_since.store(0, Relaxed);
        self.busy.send_replace(None);
        may_go_on
    }

    /// The allocator refused memory.
    pub fn memory_is_full(&self) {
        self.memory_is_full.store(true, Relaxed);
    }

    /// The interrupt handler. The engine asks only at every 10000th branch or call, so
    /// this alone is not exact, see [`watch`].
    pub fn must_interrupt(&self) -> bool {
        if self.memory_is_full.load(Relaxed) {
            self.interrupt(StopReason::Memory(self.limits.memory));
        }
        let since = self.busy_since.load(Relaxed);
        if since != 0 && self.now().saturating_sub(since) > self.limits.cpu.as_nanos() as u64 {
            self.interrupt(StopReason::Cpu(self.limits.cpu));
        }
        self.must_stop.load(Relaxed)
    }

    /// No more JavaScript. The callers wait until the thread is out of the engine.
    fn interrupt(&self, reason: StopReason) {
        let _ = self.reason.set(reason);
        self.must_stop.store(true, Relaxed);
    }

    /// No more JavaScript, and nobody waits any longer. The thread can still be inside a
    /// function of the engine that cannot be interrupted.
    pub fn stop(&self, reason: StopReason) {
        self.interrupt(reason);
        self.stopped.send_replace(self.reason.get().cloned());
    }

    /// The last thing that the thread does.
    pub fn end(&self) {
        self.ended.send_replace(true);
    }

    pub fn has_ended(&self) -> bool {
        *self.ended.borrow()
    }

    pub async fn ended(&self) {
        // The sender lives in `self`.
        let _ = self.ended.subscribe().wait_for(|ended| *ended).await;
    }

    pub async fn stopped(&self) -> StopReason {
        let mut stopped = self.stopped.subscribe();
        let reason = stopped.wait_for(Option::is_some).await;
        let reason = reason.ok().and_then(|reason| reason.clone());
        reason.unwrap_or(StopReason::Host)
    }

    pub fn stop_reason(&self) -> Option<StopReason> {
        self.stopped.borrow().clone()
    }
}

/// Stops the program when its JavaScript runs too long and the engine does not notice:
/// a loop around slow built-in functions is interrupted many seconds late, and one long
/// built-in function is not interrupted at all.
pub async fn watch(shared: &Shared) {
    let mut busy = shared.busy.subscribe();
    let limit: Duration = shared.limits.cpu + shared.limits.grace;
    loop {
        let since = match busy.wait_for(Option::is_some).await {
            Ok(since) => *since,
            Err(_) => return,
        };
        let Some(since) = since else { continue };
        let is_over = tokio::select! {
            () = tokio::time::sleep_until((since + limit).into()) => true,
            _ = busy.wait_for(|now| *now != Some(since)) => false,
        };
        if is_over && *busy.borrow() == Some(since) {
            shared.stop(StopReason::Cpu(shared.limits.cpu));
            return;
        }
    }
}
