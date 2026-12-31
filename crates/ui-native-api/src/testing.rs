//! The app loop for tests: without a display, on the thread of the test. The test reads
//! the window and uses it like a screen reader does.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    App, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    PlatformInput, Point, Role, TestAppContext, TestDispatcher, VisualTestContext, Window, point,
    px, size,
};
use gpui_base::test_support::{ElementSnapshot, snapshots};
use serde_json::Value;

use crate::{UiThread, look, ui_thread};

/// How long a test waits for something that should happen.
const PATIENCE: Duration = Duration::from_secs(20);

/// An app that draws into a picture with the GPU, without a window. A measurement of
/// frames uses it. It must be made on the main thread.
pub fn drawing_app() -> gpui::HeadlessAppContext {
    let text_system = gpui_platform::current_platform(true).text_system();
    let renderer = || gpui_platform::current_headless_renderer();
    let mut cx = gpui::HeadlessAppContext::with_platform(text_system, Arc::new(()), renderer);
    cx.update(look::install);
    cx
}

/// The app loop for pictures: the window of mh, drawn with the GPU into a file. Tests
/// read what the window says. This is for a person who wants to see how it looks. It
/// must be made on the main thread.
pub struct Drawing {
    cx: gpui::HeadlessAppContext,
    pub ui: UiThread,
}

impl Default for Drawing {
    fn default() -> Self {
        Self::new()
    }
}

impl Drawing {
    pub fn new() -> Self {
        let text_system = gpui_platform::current_platform(true).text_system();
        let renderer = || gpui_platform::current_headless_renderer();
        let assets = Arc::new(gpui_kit_assets::AllAssets);
        let mut cx = gpui::HeadlessAppContext::with_platform(text_system, assets, renderer);
        // The threads of tokio wake the tasks of this one.
        cx.allow_parking();
        let (ui, app) = ui_thread();
        cx.update(|cx| app.attach_to_test(cx));
        let ui = ui.without_displays();
        Self { cx, ui }
    }

    /// Runs the app loop until `is_done`, or panics when that takes too long.
    pub fn until(&mut self, what: &str, mut is_done: impl FnMut() -> bool) {
        let start = Instant::now();
        loop {
            self.cx.run_until_parked();
            if is_done() {
                return;
            }
            assert!(start.elapsed() < PATIENCE, "no {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Runs the app loop for this long, for what has no end to wait for.
    pub fn settle(&mut self, time: Duration) {
        let start = Instant::now();
        self.until("end of the wait", || start.elapsed() >= time);
    }

    /// Does something with the app, like a job from a plugin.
    pub fn update<R>(&mut self, change: impl FnOnce(&mut gpui::App) -> R) -> R {
        self.cx.update(change)
    }

    /// Presses keys and types text like [`Screen::press`] and [`Screen::write`] do:
    /// `secondary-k`, then the characters of `text`.
    pub fn press(&mut self, keys: &str, text: &str) -> anyhow::Result<()> {
        let window = self.cx.update(|cx| cx.windows().pop());
        let window = window.ok_or_else(|| anyhow::anyhow!("there is no window"))?;
        let os = self.cx.update(|cx| cx.platform_info().os);
        let mut strokes = Vec::new();
        for keys in keys.split_whitespace() {
            strokes.push(gpui::Keystroke::parse_with_os(keys, os)?);
        }
        strokes.extend(text.chars().map(|c| gpui::Keystroke {
            modifiers: Modifiers::none(),
            key: c.to_string(),
            key_char: Some(c.to_string()),
        }));
        for stroke in strokes {
            self.cx.run_until_parked();
            self.cx.update_window(window, |_, window, cx| {
                // The window knows where the keys go after it was drawn.
                window.draw(cx).clear(cx);
                window.dispatch_keystroke(stroke, cx);
            })?;
        }
        self.cx.run_until_parked();
        Ok(())
    }

    /// Makes the window as large as this, in pixels.
    pub fn resize(&mut self, width: f32, height: f32) -> anyhow::Result<()> {
        let window = self.cx.update(|cx| cx.windows().pop());
        let window = window.ok_or_else(|| anyhow::anyhow!("there is no window"))?;
        self.cx.update_window(window, |_, window, cx| {
            window.resize(size(px(width), px(height)));
            window.bounds_changed(cx);
        })?;
        self.cx.run_until_parked();
        Ok(())
    }

    /// Waits for a button, an input or an item of a menu, and clicks on it. The mouse
    /// stays there.
    pub fn click(&mut self, label: &str) -> anyhow::Result<()> {
        let window = self.cx.update(|cx| cx.windows().pop());
        let window = window.ok_or_else(|| anyhow::anyhow!("there is no window"))?;
        let start = Instant::now();
        let mut at = None;
        // A menu that has just opened can still move to its place.
        let at = loop {
            self.cx.run_until_parked();
            let find = |_, window: &mut Window, cx: &mut App| control(window, cx, label);
            let found = self.cx.update_window(window, find)?;
            match found {
                Some(found) if Some(found) == at => break found,
                found => at = found,
            }
            anyhow::ensure!(start.elapsed() < PATIENCE, "there is no {label}");
            std::thread::sleep(Duration::from_millis(2));
        };
        let (button, modifiers) = (MouseButton::Left, Modifiers::none());
        let events = [
            PlatformInput::MouseMove(MouseMoveEvent {
                position: at,
                pressed_button: None,
                modifiers,
            }),
            PlatformInput::MouseDown(MouseDownEvent {
                button,
                position: at,
                modifiers,
                click_count: 1,
                first_mouse: false,
            }),
            PlatformInput::MouseUp(MouseUpEvent {
                button,
                position: at,
                modifiers,
                click_count: 1,
            }),
        ];
        for event in events {
            self.cx.update_window(window, |_, window, cx| {
                window.dispatch_event(event, cx);
            })?;
            self.cx.run_until_parked();
        }
        Ok(())
    }

    /// Draws the window and writes it as a PNG file.
    pub fn picture(&mut self, file: &std::path::Path) -> anyhow::Result<()> {
        let window = self.cx.update(|cx| cx.windows().pop());
        let window = window.ok_or_else(|| anyhow::anyhow!("there is no window"))?;
        self.cx.run_until_parked();
        self.cx
            .update_window(window, |_, window, cx| window.draw(cx).clear(cx))?;
        let image = self.cx.capture_screenshot(window)?;
        image.save(file)?;
        Ok(())
    }
}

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
        cx.update(|cx| {
            app.attach_to_test(cx);
            // Without a name, the system of the test shows no notifications.
            cx.set_app_identity("mh", "mh");
        });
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

    /// The title and the body of each notification that gpui gave to the system.
    pub fn system_notifications(&self) -> Vec<(String, String)> {
        let shown = self.cx.shown_system_notifications().into_iter();
        shown
            .map(|n| (n.title.to_string(), n.body.to_string()))
            .collect()
    }

    /// Clicks on the notification of the system with this title.
    pub fn click_system_notification(&mut self, title: &str) {
        let mut shown = self.cx.shown_system_notifications().into_iter();
        let shown = shown.find(|n| n.title == title);
        let response = gpui::SystemNotificationResponse {
            tag: shown.expect("a notification with this title").tag,
            action_id: None,
        };
        self.cx.simulate_system_notification_response(response);
        self.cx.run_until_parked();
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

    /// Where the user can click on the control with this label now.
    fn place_of(&mut self, label: &str) -> Option<Point<Pixels>> {
        let mut window = self.window()?;
        window.update(|window, cx| control(window, cx, label))
    }

    /// Whether there is a button, an input or an item of a menu with this label that
    /// takes a click now.
    pub fn can_click(&mut self, label: &str) -> bool {
        self.place_of(label).is_some()
    }

    /// Waits for a button, an input or an item of a menu, and clicks on it. One that is
    /// off does not count: a user has to wait for it too.
    pub fn click(&mut self, label: &str) {
        let mut at = None;
        self.until(label, |screen| {
            let found = screen.place_of(label);
            // A menu that has just opened can still move to its place. The click is for
            // where the element stays, so it has to be there in two frames.
            let is_still = found.is_some() && found == at;
            at = found;
            is_still
        });
        let mut window = self.window().expect("the button is in a window");
        let at = at.expect("the button was found");
        window.simulate_click(at, Modifiers::none());
    }

    /// The centre of a visible control, in the coordinates that `drag` uses.
    pub fn center(&mut self, label: &str) -> (f32, f32) {
        let at = self.place_of(label).unwrap_or_else(|| panic!("no {label}"));
        (at.x.as_f32(), at.y.as_f32())
    }

    /// Presses the mouse at one place of the window and lets it go at another one, in
    /// pixels from the top left corner.
    pub fn drag(&mut self, from: (f32, f32), to: (f32, f32)) {
        let mut window = self.window().expect("a window");
        window.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        let at = |(x, y): (f32, f32)| point(px(x), px(y));
        let none = Modifiers::none();
        window.simulate_mouse_move(at(from), None, none);
        window.simulate_mouse_down(at(from), MouseButton::Left, none);
        // In two steps: a drag starts only after the mouse has moved a little.
        let middle = ((from.0 + to.0) / 2.0, (from.1 + to.1) / 2.0);
        for step in [middle, to] {
            window.simulate_mouse_move(at(step), MouseButton::Left, none);
            window.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
        }
        window.simulate_mouse_up(at(to), MouseButton::Left, none);
    }

    /// Makes the window as large as this, in pixels.
    pub fn resize(&mut self, width: f32, height: f32) {
        let window = self.window().expect("a window");
        window.simulate_resize(size(px(width), px(height)));
    }

    /// The user goes to another program, or comes back.
    pub fn set_in_front(&mut self, is_in_front: bool) {
        let mut window = self.window().expect("a window");
        match is_in_front {
            true => window.update(|window, _| window.activate_window()),
            false => window.deactivate_window(),
        }
        self.cx.run_until_parked();
    }

    /// The user copies a text in another program.
    pub fn copy(&mut self, text: &str) {
        let item = gpui::ClipboardItem::new_string(text.to_string());
        self.cx.update(|cx| cx.write_to_clipboard(item));
    }

    /// The user copies a picture in another program. The clipboard says that it is a
    /// PNG, whatever the bytes are.
    pub fn copy_picture(&mut self, bytes: &[u8]) {
        let picture = gpui::Image::from_bytes(gpui::ImageFormat::Png, bytes.to_vec());
        let item = gpui::ClipboardItem::new_image(&picture);
        self.cx.update(|cx| cx.write_to_clipboard(item));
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

/// Draws a frame, and says where the control with this label is in it.
fn control(window: &mut Window, cx: &mut App, label: &str) -> Option<Point<Pixels>> {
    window.refresh();
    window.draw(cx).clear(cx);
    let controls = [
        Role::Button,
        Role::TextInput,
        Role::MultilineTextInput,
        Role::PasswordInput,
        Role::MenuItem,
        Role::MenuItemCheckBox,
        Role::Tab,
        Role::Switch,
        Role::CheckBox,
    ];
    let is_it = |element: &ElementSnapshot| {
        let role = element.role();
        let is_control = role.is_some_and(|role| controls.contains(&role));
        let is_off = element.disabled() == Some(true);
        is_control && !is_off && element.label() == Some(label) && element.visible()
    };
    let found = snapshots(window).into_iter().find(is_it);
    found.map(|element| element.bounds().center())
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
