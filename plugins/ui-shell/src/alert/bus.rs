//! The notifications of a Linux desktop, over the session bus. gpui has them too, but it
//! does not say when there is no service that shows them.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{Clicked, Notifier};

/// The most notifications that wait for a click at the same time. Each one keeps a
/// thread until the user clicks it or closes it.
const MAX_WAITING: usize = 8;

#[derive(Default)]
pub struct Bus {
    waiting: Arc<AtomicUsize>,
}

impl Bus {
    /// Runs `wait` on a thread of its own, if there are not too many already. Returns
    /// whether it does.
    fn in_the_background(&self, wait: impl FnOnce() + Send + 'static) -> bool {
        if self.waiting.fetch_add(1, Ordering::SeqCst) >= MAX_WAITING {
            self.waiting.fetch_sub(1, Ordering::SeqCst);
            return false;
        }
        let waiting = self.waiting.clone();
        let thread = std::thread::Builder::new().name("notification".into());
        let started = thread.spawn(move || {
            wait();
            waiting.fetch_sub(1, Ordering::SeqCst);
        });
        if started.is_err() {
            self.waiting.fetch_sub(1, Ordering::SeqCst);
        }
        started.is_ok()
    }
}

impl Notifier for Bus {
    fn show(&self, title: &str, body: &str, clicked: Clicked) -> Result<(), String> {
        let mut notification = notify_rust::Notification::new();
        notification.summary(title).body(body).appname("mh");
        notification.action("default", "Open");
        // Without a session bus or a notification service this fails at once.
        let handle = notification.show().map_err(|error| error.to_string())?;
        self.in_the_background(move || {
            let mut clicked = Some(clicked);
            handle.wait_for_action(|action| {
                if action == "default"
                    && let Some(clicked) = clicked.take()
                {
                    clicked();
                }
            });
        });
        Ok(())
    }
}
