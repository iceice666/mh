//! Notifications of the system. What real systems do is in `plans/milestones.md`,
//! "系統通知的結果".

use std::sync::Arc;

use ui_native_api::UiThread;

#[cfg(any(target_os = "macos", test))]
mod center;

/// What the user does after a click: the window comes to the front.
pub type Clicked = Box<dyn FnOnce() + Send>;

/// Shows a notification outside of the window.
pub trait Notifier: Send + Sync {
    /// An error means that this system shows none, and the window has to say it
    /// itself. On macOS there is no error when the user does not allow notifications.
    fn show(&self, title: &str, body: &str, clicked: Clicked) -> Result<(), String>;
}

/// The notifications of this system.
#[cfg(target_os = "macos")]
pub fn system(ui: &UiThread) -> Arc<dyn Notifier> {
    match ui_native_api::app_bundle() {
        Some(_) => Arc::new(center::Center::new(ui.clone())),
        None => Arc::new(NoBundle),
    }
}

/// macOS shows notifications only for an app, and mh is one after `just app`. A program
/// without a bundle, like the one of `cargo run`, has none.
#[cfg(target_os = "macos")]
struct NoBundle;

#[cfg(target_os = "macos")]
impl Notifier for NoBundle {
    fn show(&self, _: &str, _: &str, _: Clicked) -> Result<(), String> {
        Err("this program is not in an app bundle".to_string())
    }
}

#[cfg(not(target_os = "macos"))]
pub fn system(_: &UiThread) -> Arc<dyn Notifier> {
    Arc::new(bus::Bus::default())
}

#[cfg(not(target_os = "macos"))]
mod bus;
