//! A window without a display, for the tests of the plugins of the window. The test
//! files that need it name this file with `#[path]`.

#![allow(dead_code)]

use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use mh_cli::{BUILT_IN_PROFILES, Host, Table, Window, build};
use mh_core::{Plugin, PluginState, Runtime};
use mh_profile::{Paths, Profiles};
use tokio::sync::mpsc;
use ui_native_api::testing::Screen;

use crate::common::FakeLlm;
use crate::common::remote::TOKEN;

/// Keeps the notifications that would go to the system, and what a click on each does.
/// With the second one set, the system shows none.
#[derive(Default)]
pub struct Notifications(
    pub Mutex<Vec<(String, String, Option<ui_shell::Clicked>)>>,
    pub AtomicBool,
);

impl ui_shell::Notifier for Notifications {
    fn show(&self, title: &str, body: &str, clicked: ui_shell::Clicked) -> Result<(), String> {
        if self.1.load(Ordering::SeqCst) {
            return Err("nobody shows them".to_string());
        }
        let shown = (title.to_string(), body.to_string(), Some(clicked));
        self.0.lock().unwrap().push(shown);
        Ok(())
    }
}

pub struct Test {
    pub screen: Screen,
    pub tokio: tokio::runtime::Runtime,
    pub window: Window,
    pub closed: mpsc::UnboundedReceiver<()>,
    pub notifications: Arc<Notifications>,
}

pub type Plugins = Vec<Arc<dyn Plugin>>;

impl Test {
    pub fn new(screen: Screen) -> Self {
        let (send, closed) = mpsc::unbounded_channel();
        let tokio = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build();
        let notifications = Arc::new(Notifications::default());
        let window = Window {
            ui: screen.ui.clone(),
            closed: send,
            notifier: Some(notifications.clone()),
        };
        Self {
            screen,
            tokio: tokio.unwrap(),
            window,
            closed,
            notifications,
        }
    }

    /// Waits for the next notification that would go to the system.
    pub fn notification(&mut self) -> (String, String, Option<ui_shell::Clicked>) {
        let all = self.notifications.clone();
        let is_there = |_: &mut Screen| !all.0.lock().unwrap().is_empty();
        self.screen.until("notification of the system", is_there);
        let shown = self.notifications.0.lock().unwrap().pop();
        shown.expect("it was there")
    }

    /// Waits for work on tokio, while the app loop runs.
    pub fn wait<T: Send + 'static>(&mut self, work: impl Future<Output = T> + Send + 'static) -> T {
        let work = self.tokio.spawn(work);
        self.screen.until("end of the work", |_| work.is_finished());
        self.tokio.block_on(work).unwrap()
    }

    /// Conversation tests start directly in chat, with both sides open.
    pub fn plugins(&self, dir: &Path, name: &str, llm: &FakeLlm) -> (Runtime, Plugins) {
        self.load(dir, name, llm, true)
    }

    /// The unmodified profile, including its initial workspace.
    pub fn profile(&self, dir: &Path, name: &str, llm: &FakeLlm) -> (Runtime, Plugins) {
        self.load(dir, name, llm, false)
    }

    fn load(&self, dir: &Path, name: &str, llm: &FakeLlm, chat: bool) -> (Runtime, Plugins) {
        let paths = Paths::under(&dir.join("mh"));
        std::fs::create_dir_all(&paths.config).unwrap();
        let profiles = Profiles {
            builtin: BUILT_IN_PROFILES,
            dir: paths.config.clone(),
        };
        let profile = if chat && matches!(name, "desktop" | "remote") {
            let path = paths.config.join(format!("{name}.toml"));
            let base = if path.exists() {
                std::fs::read_to_string(path).unwrap()
            } else {
                format!("[profile]\nextends = \"{name}\"\n")
            };
            profiles
                .parse(
                    name,
                    &format!("{base}\n[plugin.ui-shell]\nnative = false\n"),
                )
                .unwrap()
        } else {
            profiles.read(name).unwrap()
        };
        let host = Host::new(paths, dir.to_path_buf(), Runtime::new());
        let host = host.with_window(Some(self.window.clone()));
        let wanted = |name: &str| !(name.starts_with("llm-") || chat && name == "ui-inbox");
        let mut plugins = build(&Table::built_in(), &profile, &host, wanted).unwrap();
        plugins.push(Arc::new(llm.clone()));
        (host.runtime, plugins)
    }
}

pub fn active(runtime: &Runtime, name: &str) -> PluginState {
    let mut all = runtime.status().into_iter();
    all.find(|plugin| plugin.name == name).unwrap().state
}

/// Whether one of the texts of the window is exactly this.
pub fn says(screen: &mut Screen, text: &str) -> bool {
    screen.text().iter().any(|said| said == text)
}

/// A window for the server at `addr`. Its directories are in `dir/client`.
pub fn remote(test: &Test, dir: &Path, addr: SocketAddr) -> (Runtime, Plugins) {
    let paths = Paths::under(&dir.join("client/mh"));
    std::fs::create_dir_all(&paths.config).unwrap();
    std::fs::write(paths.config.join("token"), format!("{TOKEN}\n")).unwrap();
    let text =
        format!("[profile]\nextends = \"remote\"\n[plugin.rpc-client]\nurl = \"ws://{addr}\"\n");
    std::fs::write(paths.config.join("remote.toml"), text).unwrap();
    let (runtime, mut plugins) = test.plugins(&dir.join("client"), "remote", &FakeLlm::default());
    // The model is on the server.
    plugins.pop();
    (runtime, plugins)
}

/// Waits for the row of a session in the list, and gives its label, which can end with
/// the state. The conversation can have the title before the list does.
pub fn row(screen: &mut Screen, title: &str) -> String {
    let start = format!("{title}, ");
    let mut found = None;
    screen.until(title, |screen| {
        let mut all = screen.text().into_iter();
        found = all.find(|said| said == title || said.starts_with(&start));
        found.is_some()
    });
    found.expect("it was there")
}
