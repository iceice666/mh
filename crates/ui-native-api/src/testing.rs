//! The app loop for tests: without a display, on the thread of the test. The test reads
//! the window and uses it like a screen reader does.

use std::time::{Duration, Instant};

use gpui::{Modifiers, Role, TestAppContext, TestDispatcher, VisualTestContext};
use gpui_base::test_support::{ElementSnapshot, snapshots};
use serde_json::Value;

use crate::{UiThread, ui_thread};

/// How long a test waits for something that should happen.
const PATIENCE: Duration = Duration::from_secs(20);

pub struct Screen {
    cx: TestAppContext,
    pub ui: UiThread,
}

impl Default for Screen {
    fn default() -> Self {
        Self::new()
    }
}

impl Screen {
    /// The windows are open, but nobody can see them.
    pub fn new() -> Self {
        let mut screen = Self::without_connection();
        screen.ui = screen.ui.without_displays();
        screen
    }

    /// [`UiThread::connect`] fails, like without a display server.
    pub fn without_connection() -> Self {
        let cx = TestAppContext::build(TestDispatcher::new(0), None);
        // The threads of tokio wake the tasks of this one.
        cx.executor().allow_parking();
        let (ui, app) = ui_thread();
        cx.update(|cx| app.attach_to_test(cx));
        Self { cx, ui }
    }

    /// Runs the app loop until `is_done`.
    pub fn until(&mut self, what: &str, mut is_done: impl FnMut(&mut Self) -> bool) {
        let start = Instant::now();
        loop {
            self.cx.run_until_parked();
            if is_done(self) {
                return;
            }
            if start.elapsed() > PATIENCE {
                panic!("no {what} in:\n{}", self.text().join("\n"));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    pub fn windows(&self) -> usize {
        self.cx.windows().len()
    }

    fn window(&self) -> Option<VisualTestContext> {
        let window = self.cx.windows().pop()?;
        Some(VisualTestContext::from_window(window, &self.cx))
    }

    /// What the window says to a screen reader: the label of each element, or its value.
    /// It is empty without a window.
    pub fn text(&mut self) -> Vec<String> {
        let Some(mut window) = self.window() else {
            return Vec::new();
        };
        window.simulate_accessibility_activation();
        let tree = window.update(|window, cx| {
            // The first frame switches the tree on.
            for _ in 0..2 {
                window.refresh();
                window.draw(cx).clear(cx);
            }
            window.debug_a11y_tree_json()
        });
        let tree: Value = serde_json::from_str(&tree.unwrap_or_default()).unwrap_or_default();
        let mut text = Vec::new();
        read(&tree["nodes"], &tree["root"], &mut text);
        text
    }

    /// Runs the app loop until one of the texts has `part` in it.
    pub fn shows(&mut self, part: &str) {
        self.until(part, |screen| screen.has(part));
    }

    pub fn has(&mut self, part: &str) -> bool {
        self.text().iter().any(|text| text.contains(part))
    }

    /// Waits for a button or an input and clicks on it.
    pub fn click(&mut self, label: &str) {
        let mut at = None;
        self.until(label, |screen| {
            let window = screen.window();
            let found = window.and_then(|mut window| {
                window.update(|window, cx| {
                    window.refresh();
                    window.draw(cx).clear(cx);
                    let mut all = snapshots(window).into_iter();
                    let is_it = |e: &ElementSnapshot| {
                        let is_control = matches!(e.role(), Some(Role::Button | Role::TextInput));
                        is_control && e.label() == Some(label) && e.visible()
                    };
                    all.find(is_it).map(|element| element.bounds().center())
                })
            });
            at = found;
            at.is_some()
        });
        let mut window = self.window().expect("the button is in a window");
        let at = at.expect("the button was found");
        window.simulate_click(at, Modifiers::none());
    }

    /// Types into the element with the focus. The window only gets it when it is active.
    pub fn write(&mut self, text: &str) {
        self.window().expect("a window").simulate_input(text);
    }

    /// Presses keys, like `secondary-shift-p` or `down enter`.
    pub fn press(&mut self, keys: &str) {
        let secondary = match cfg!(target_os = "macos") {
            true => "cmd-",
            false => "ctrl-",
        };
        let keys = keys.replace("secondary-", secondary);
        self.window().expect("a window").simulate_keystrokes(&keys);
    }

    /// Closes the window like the user does.
    pub fn close(&mut self) {
        let is_closing = self.window().expect("a window").simulate_close();
        assert!(is_closing, "the window does not want to close");
    }
}

fn read(nodes: &Value, id: &Value, text: &mut Vec<String>) {
    let node = &nodes[id.as_str().unwrap_or_default()];
    for part in ["label", "value"] {
        if let Some(part) = node["aria"][part].as_str()
            && !part.is_empty()
        {
            text.push(part.to_string());
        }
    }
    for child in node["children"].as_array().into_iter().flatten() {
        read(nodes, child, text);
    }
}
