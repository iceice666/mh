//! The notification center of macOS. gpui talks to it. It works only in an app bundle.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use gpui::{SharedString, SystemNotification};
use ui_native_api::UiThread;
use uuid::Uuid;

use super::{Clicked, Notifier};

/// By the tag of the notification.
type Waiting = Arc<Mutex<HashMap<SharedString, Clicked>>>;

pub struct Center {
    ui: UiThread,
    waiting: Waiting,
    listens: Arc<AtomicBool>,
}

impl Center {
    pub fn new(ui: UiThread) -> Self {
        Self {
            ui,
            waiting: Waiting::default(),
            listens: Arc::default(),
        }
    }
}

impl Notifier for Center {
    fn show(&self, title: &str, body: &str, clicked: Clicked) -> Result<(), String> {
        // Never the same as one of an earlier mh, which can still be on the screen.
        let tag = SharedString::from(Uuid::now_v7().to_string());
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.insert(tag.clone(), clicked);
        let notification = SystemNotification {
            tag,
            title: title.to_string().into(),
            body: body.to_string().into(),
            actions: Vec::new(),
        };
        let (waiting, listens) = (self.waiting.clone(), self.listens.clone());
        self.ui.send(move |cx| {
            if !listens.swap(true, Ordering::SeqCst) {
                cx.on_system_notification_response(move |response, _| {
                    let mut waiting = waiting.lock().unwrap_or_else(PoisonError::into_inner);
                    let clicked = waiting.remove(&response.tag);
                    drop(waiting);
                    if let Some(clicked) = clicked {
                        clicked();
                    }
                });
            }
            cx.show_system_notification(notification);
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use ui_native_api::testing::Screen;

    use super::*;

    #[test]
    fn a_click_belongs_to_its_notification() {
        let mut screen = Screen::new();
        let center = Center::new(screen.ui.clone());
        let (send, clicks) = mpsc::channel();
        for name in ["first", "second"] {
            let send = send.clone();
            let clicked = Box::new(move || send.send(name).unwrap());
            center.show(name, "The turn is done.", clicked).unwrap();
        }
        let both = |screen: &mut Screen| screen.system_notifications().len() == 2;
        screen.until("two notifications", both);
        assert_eq!(
            screen.system_notifications(),
            [
                ("first".to_string(), "The turn is done.".to_string()),
                ("second".to_string(), "The turn is done.".to_string()),
            ]
        );
        screen.click_system_notification("second");
        screen.click_system_notification("first");
        // The second click on the same one does nothing.
        screen.click_system_notification("first");
        assert_eq!(clicks.try_iter().collect::<Vec<_>>(), ["second", "first"]);
    }
}
