//! Notifications of the system. What real systems do is in `plans/milestones.md`,
//! "系統通知的結果".

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// What the user does after a click: the window comes to the front.
pub type Clicked = Box<dyn FnOnce() + Send>;

/// Shows a notification outside of the window.
pub trait Notifier: Send + Sync {
    /// An error means that this system shows none, and the window has to say it
    /// itself. On macOS there is no error also when nothing is shown.
    fn show(&self, title: &str, body: &str, clicked: Clicked) -> Result<(), String>;
}

/// The most notifications that wait for a click at the same time. Each one keeps a
/// thread until the user clicks it or closes it.
const MAX_WAITING: usize = 8;

#[derive(Default)]
pub struct System {
    waiting: Arc<AtomicUsize>,
}

impl System {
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

#[cfg(target_os = "macos")]
impl Notifier for System {
    fn show(&self, title: &str, body: &str, clicked: Clicked) -> Result<(), String> {
        use mac_notification_sys::{Notification, NotificationResponse, set_application};

        // A binary without an app bundle sends in the name of another app. The default
        // of the library is refused by the system, and it says nothing about that.
        static BORROWED: std::sync::Once = std::sync::Once::new();
        BORROWED.call_once(|| drop(set_application("com.apple.Terminal")));
        let (title, body) = (title.to_string(), body.to_string());
        let send = move |wait: bool| {
            let mut notification = Notification::new();
            notification
                .title(&title)
                .message(&body)
                .wait_for_click(wait);
            notification.send()
        };
        let waits = self.in_the_background({
            let send = send.clone();
            move || {
                if let Ok(NotificationResponse::Click) = send(true) {
                    clicked();
                }
            }
        });
        if !waits {
            send(false).map_err(|error| error.to_string())?;
        }
        Ok(())
    }
}

#[cfg(not(target_os = "macos"))]
impl Notifier for System {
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
