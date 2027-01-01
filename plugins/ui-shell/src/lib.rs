//! The window. It shows the views of the other plugins, their commands and their status
//! items, also those from the side of the agent.

mod alert;
mod commands;
mod files;
mod frame;
mod layout;
mod panel;
mod profile;
mod settings;
mod window;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use contract_remote::{ConnectionName, LinkChanged, LinkWatch};
use contract_session::{Seq, SessionId};
use contract_ui::{
    Action, Alert, Command, Contribution, ContributionId, DataContribution, Insert, ModelChoice,
    OnAction, Prefs, Slot, UiError, UiFeed, UiShell,
};
use futures_util::StreamExt as _;
use gpui::App;
use mh_core::{Context, Manifest, Plugin, async_trait};
use serde_json::{Map, Value};
use tokio::sync::{Notify, broadcast, mpsc, oneshot, watch};
use ui_native_api::{Badge, UiThread, ViewFactory, ViewHost, ViewInfo};
use uuid::Uuid;

pub use crate::alert::{Clicked, Notifier};
use crate::commands::Side;
use crate::files::Files;
pub use crate::profile::ProfileEditor;

/// Before the feed is asked for again.
const RETRY: Duration = Duration::from_secs(2);

/// How long the state of the window waits for more changes before it is written.
const WRITE_AFTER: Duration = Duration::from_secs(1);

/// The key in `window.json` for the session that the user looked at.
const SESSION: &str = "shell.session";

/// How many things for the input a slow conversation can be behind.
const INSERTS: usize = 64;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    #[serde(default)]
    pub native: bool,
}

pub struct UiShellPlugin {
    profile: Option<ProfileEditor>,
    native: bool,
    ui: UiThread,
    closed: mpsc::UnboundedSender<()>,
    files: Files,
    notifier: Arc<dyn Notifier>,
}

impl UiShellPlugin {
    /// `closed` gets a message when the user closes the window. The host should stop
    /// then. `config` has `window.toml`, and `state` gets `window.json`.
    pub fn new(
        ui: UiThread,
        closed: mpsc::UnboundedSender<()>,
        config: &Path,
        state: &Path,
    ) -> Self {
        Self {
            profile: None,
            native: false,
            notifier: alert::system(&ui),
            ui,
            closed,
            files: Files::new(config, state),
        }
    }

    pub fn with_profile(mut self, editor: ProfileEditor) -> Self {
        self.profile = Some(editor);
        self
    }

    /// Share preferences but keep the two window layouts independent.
    pub fn with_settings(mut self, settings: Settings) -> Self {
        self.native = settings.native;
        if self.native {
            self.files.state.set_file_name(files::INBOX_STATE);
        }
        self
    }

    /// Shows the notifications in another way than the system does, for a test.
    pub fn with_notifier(mut self, notifier: Arc<dyn Notifier>) -> Self {
        self.notifier = notifier;
        self
    }
}

/// What the window and the plugins on tokio both use.
pub(crate) struct Shared {
    pub native: bool,
    pub workspace: watch::Sender<String>,
    pub ui: UiThread,
    files: Files,
    state: Mutex<Map<String, Value>>,
    /// The state has to be written.
    dirty: Notify,
    pub prefs: watch::Sender<Prefs>,
    /// What is wrong with `window.toml`, for the user.
    pub problem: Option<String>,
    pub session: watch::Sender<Option<SessionId>>,
    /// The server whose sessions the window shows. Empty for the first one.
    place: watch::Sender<String>,
    /// The agent is on a server, also when `place` is empty.
    is_remote: bool,
    model: watch::Sender<ModelChoice>,
    inserts: broadcast::Sender<(Option<SessionId>, Insert)>,
    messages: broadcast::Sender<(SessionId, Seq)>,
    jobs: broadcast::Sender<String>,
    /// The commands that the window lists. `window::Shell` has them, and sends them
    /// here for the plugins of the window.
    commands: watch::Sender<Vec<Contribution>>,
    pub notifier: Arc<dyn Notifier>,
}

impl Shared {
    /// The key of a plugin for the place of now. The first place has the plain keys,
    /// so that a window without a server and a window for one server keep the same.
    fn placed(&self, key: &str) -> String {
        match self.place.borrow().as_str() {
            "" if self.native && self.is_remote => format!("{key}@{}", ConnectionName::DEFAULT),
            "" => key.to_string(),
            place => format!("{key}@{place}"),
        }
    }

    /// The window shows another server from now on.
    fn move_to(&self, place: &str) {
        let is_new = self.place.send_if_modified(|now| {
            let is_new = now != place;
            if is_new {
                *now = place.to_string();
            }
            is_new
        });
        // The session on the screen belongs to the server of before. Not through
        // `show_session`: that would write it into the state of the new place.
        if is_new {
            self.session.send_replace(None);
        }
    }

    fn machine(&self) -> String {
        let place = self.place.borrow().clone();
        match (place.is_empty(), self.is_remote) {
            (false, _) => place,
            (true, true) => ConnectionName::DEFAULT.to_string(),
            (true, false) if cfg!(target_os = "macos") => "This Mac".to_string(),
            (true, false) => "This computer".to_string(),
        }
    }

    pub fn state(&self, key: &str) -> Option<Value> {
        lock(&self.state).get(key).cloned()
    }

    pub fn set_state(&self, key: &str, value: Value) {
        let mut state = lock(&self.state);
        if state.get(key) != Some(&value) {
            state.insert(key.to_string(), value);
            self.dirty.notify_one();
        }
    }

    /// Changes the settings for everybody who watches, and writes the file.
    pub fn set_prefs(&self, prefs: Prefs) {
        let is_new = self.prefs.send_if_modified(|old| {
            let is_new = *old != prefs;
            *old = prefs.clone();
            is_new
        });
        if is_new && let Err(error) = self.files.write_prefs(&prefs) {
            let file = self.files.prefs.display().to_string();
            tracing::warn!(file, %error, "cannot write the settings of the window");
        }
    }

    fn write_state(&self) {
        let state = lock(&self.state).clone();
        if let Err(error) = self.files.write_state(&state) {
            let file = self.files.state.display().to_string();
            tracing::warn!(file, %error, "cannot write the state of the window");
        }
    }
}

/// Writes the state a moment after it changed, so that a drag is one write.
async fn keep_state(ctx: Context, shared: Arc<Shared>) {
    let stop = ctx.cancel_token();
    loop {
        let wait = async {
            shared.dirty.notified().await;
            tokio::time::sleep(WRITE_AFTER).await;
        };
        if stop.run_until_cancelled(wait).await.is_none() {
            return;
        }
        // Finish an in-flight write before the final save uses the same file.
        let writer = shared.clone();
        let _ = tokio::task::spawn_blocking(move || writer.write_state()).await;
    }
}

/// The user used a command or a status item.
struct Invoked {
    side: Side,
    id: ContributionId,
    action: Action,
}

#[async_trait]
impl Plugin for UiShellPlugin {
    fn manifest(&self) -> Manifest {
        Manifest::new("ui-shell")
            .requires::<dyn UiFeed>()
            .provides::<dyn UiShell>()
            .provides::<dyn ViewHost>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let feed = ctx.require::<dyn UiFeed>()?;
        let ui = self.ui.clone();
        ctx.effect({
            let ui = ui.clone();
            async move { ui.disconnect().await }
        })?;
        ui.connect().await?;

        let files = self.files.clone();
        let read = move || (files.read_prefs(), files.read_state());
        let ((prefs, problem), state) = tokio::task::spawn_blocking(read).await?;
        // The session of the last time, if the user wants to go on there.
        let last = state.get(SESSION).cloned();
        let last = last.and_then(|id| serde_json::from_value::<SessionId>(id).ok());
        let last = last.filter(|_| !self.native && prefs.general.restore_session);
        // Only the client of a server answers.
        let (answer, mut answers) = mpsc::unbounded_channel();
        ctx.emit(LinkWatch { answer }).await;
        let is_remote = answers.try_recv().is_ok();
        let shared = Arc::new(Shared {
            native: self.native,
            workspace: watch::Sender::new(if self.native { "inbox" } else { "chat" }.into()),
            ui: ui.clone(),
            files: self.files.clone(),
            state: Mutex::new(state),
            dirty: Notify::new(),
            prefs: watch::Sender::new(prefs),
            problem,
            session: watch::Sender::new(last),
            place: watch::Sender::new(String::new()),
            is_remote,
            model: watch::Sender::default(),
            inserts: broadcast::Sender::new(INSERTS),
            messages: broadcast::Sender::new(INSERTS),
            jobs: broadcast::Sender::new(INSERTS),
            commands: watch::Sender::default(),
            notifier: self.notifier.clone(),
        });
        // What changed in the last second is written when the plugin stops.
        ctx.effect({
            let shared = shared.clone();
            async move {
                let _ = tokio::task::spawn_blocking(move || shared.write_state()).await;
            }
        })?;
        ctx.spawn(keep_state(ctx.clone(), shared.clone()))?;
        // `rpc-client` waits for this handler before it connects to another server. So
        // nothing of the new server arrives while the state is the one of before.
        let moved = shared.clone();
        ctx.on::<LinkChanged>(move |change: Arc<LinkChanged>| {
            let place = match change.connection.is_default() {
                true => "",
                false => change.connection.0.as_str(),
            };
            moved.move_to(place);
            async { Ok(()) }
        })?;

        let (invoke, invoked) = mpsc::unbounded_channel();
        let (released, is_released) = oneshot::channel();
        ctx.effect({
            let ui = ui.clone();
            async move {
                let _ = ui.run(window::close).await;
                let _ = ui.unless_ended(is_released).await;
                // The main thread drops the views after that message.
                let _ = ui.run(|_| ()).await;
            }
        })?;
        let (closed, for_window) = (self.closed.clone(), shared.clone());
        let open = |cx: &mut App| window::open(invoke, for_window, closed, released, cx);
        ui.run_task(open).await??;

        let host = Arc::new(Host {
            ui,
            shared,
            actions: Arc::default(),
        });
        host.add_own(&ctx)?;
        if let Some(editor) = self.profile.clone() {
            let (info, page) = profile::page(editor);
            host.add_view(&ctx, Slot::Settings, info, page)?;
        }
        ctx.spawn(run_actions(
            ctx.clone(),
            host.clone(),
            feed.clone(),
            invoked,
        ))?;
        ctx.spawn(show_feed(ctx.clone(), host.ui.clone(), feed))?;
        ctx.provide::<dyn UiShell>(host.clone())?;
        ctx.provide::<dyn ViewHost>(host)?;
        Ok(())
    }
}

/// Shows what the plugins on the side of the agent add.
async fn show_feed(ctx: Context, ui: UiThread, feed: Arc<dyn UiFeed>) {
    let stop = ctx.cancel_token();
    let work = async {
        loop {
            match feed.subscribe().await {
                Ok(mut all) => {
                    while let Some(all) = all.next().await {
                        ui.send(|cx| window::update(cx, |shell, _, cx| shell.set_feed(all, cx)));
                    }
                }
                Err(error @ UiError::NotExported(_)) => {
                    tracing::info!(%error, "there are no commands of the server");
                    return;
                }
                Err(error) => tracing::warn!(%error, "cannot get the commands of the agent"),
            }
            tokio::time::sleep(RETRY).await;
        }
    };
    tokio::select! {
        () = work => {}
        () = stop.cancelled() => {}
    }
}

/// Runs the commands, each one in its own task.
async fn run_actions(
    ctx: Context,
    host: Arc<Host>,
    feed: Arc<dyn UiFeed>,
    mut invoked: mpsc::UnboundedReceiver<Invoked>,
) {
    let stop = ctx.cancel_token();
    loop {
        let next = tokio::select! {
            next = invoked.recv() => next,
            () = stop.cancelled() => return,
        };
        let Some(Invoked { side, id, action }) = next else {
            return;
        };
        let (host, feed, stop) = (host.clone(), feed.clone(), stop.clone());
        let work = async move {
            let result = match side {
                Side::Agent => feed.invoke(id, action).await,
                Side::Window => host.run(&id, action).await,
            };
            match result {
                Ok(None) => {}
                Ok(Some(text)) => host.notify(text),
                Err(error) => host.show(error.to_string(), true),
            }
        };
        let _ = ctx.spawn(async move {
            tokio::select! {
                () = work => {}
                () = stop.cancelled() => {}
            }
        });
    }
}

/// `UiShell` and `ViewHost`. Everything that is on the screen is in `window::Shell`, on the
/// main thread.
struct Host {
    ui: UiThread,
    shared: Arc<Shared>,
    actions: Arc<Mutex<HashMap<ContributionId, OnAction>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn new_id() -> ContributionId {
    ContributionId(Uuid::now_v7().to_string())
}

/// The name of the plugin, also for a child scope of it.
fn plugin(ctx: &Context) -> String {
    let name = ctx.path().split('/').next();
    name.unwrap_or_default().to_string()
}

impl Host {
    /// The commands and the settings pages of the window itself.
    fn add_own(&self, ctx: &Context) -> anyhow::Result<()> {
        let keys = ["secondary-b", "secondary-alt-b", "secondary-j"];
        for (slot, keys) in layout::PANES.into_iter().zip(keys) {
            let command = Command {
                name: Some(format!("shell.toggle_{}", layout::name(slot))),
                title: format!("Show or hide the {}", layout::title(slot)),
                shortcut: Some(keys.to_string()),
                action: Action::new("toggle"),
            };
            let ui = self.ui.clone();
            let toggle = ctx.callback(move |_: Action| {
                ui.send(move |cx| window::update(cx, |shell, _, cx| shell.toggle(slot, cx)));
                async { Ok(None) }
            });
            self.contribute(ctx, DataContribution::Command(command), toggle)?;
        }
        let command = Command {
            name: Some("shell.settings".to_string()),
            title: "Open the settings".to_string(),
            shortcut: Some("secondary-,".to_string()),
            action: Action::new("settings"),
        };
        let ui = self.ui.clone();
        let open = ctx.callback(move |_: Action| {
            ui.send(|cx| {
                window::update(cx, |shell, window, cx| {
                    shell.open_settings(None, window, cx)
                });
            });
            async { Ok(None) }
        });
        self.contribute(ctx, DataContribution::Command(command), open)?;
        for (info, page) in settings::pages(&self.shared) {
            self.add_view(ctx, Slot::Settings, info, page)?;
        }
        Ok(())
    }

    async fn run(&self, id: &ContributionId, action: Action) -> Result<Option<String>, UiError> {
        let on_action = lock(&self.actions).get(id).cloned();
        let result = on_action.ok_or(UiError::NotFound)?.call(action).await;
        result
            .map_err(|_| UiError::Stopped)?
            .map_err(UiError::Failed)
    }

    fn show(&self, text: String, is_error: bool) {
        self.ui.send(move |cx| {
            window::update(cx, |_, window, cx| {
                window::notify(text, is_error, window, cx);
            });
        });
    }
}

impl UiShell for Host {
    fn contribute(
        &self,
        ctx: &Context,
        item: DataContribution,
        on_action: OnAction,
    ) -> mh_core::Result<ContributionId> {
        let id = new_id();
        lock(&self.actions).insert(id.clone(), on_action);
        let new = Contribution {
            id: id.clone(),
            plugin: plugin(ctx),
            item,
        };
        // Before the effect: the scope can end at any time, and the main thread must get
        // the item before it is told to remove it.
        self.ui
            .send(|cx| window::update(cx, |shell, _, cx| shell.add(new, cx)));
        let undo = ctx.effect({
            let (ui, actions, id) = (self.ui.clone(), self.actions.clone(), id.clone());
            async move {
                lock(&actions).remove(&id);
                let remove = move |cx: &mut App| {
                    window::update(cx, |shell, _, cx| shell.remove(&id, cx));
                };
                let _ = ui.run(remove).await;
            }
        });
        if undo.is_err() {
            self.remove(&id);
        }
        undo.map(|()| id)
    }

    fn remove(&self, id: &ContributionId) {
        lock(&self.actions).remove(id);
        let id = id.clone();
        self.ui
            .send(move |cx| window::update(cx, |shell, _, cx| shell.remove(&id, cx)));
    }

    fn notify(&self, text: String) {
        self.show(text, false);
    }

    fn session(&self) -> watch::Receiver<Option<SessionId>> {
        self.shared.session.subscribe()
    }

    fn show_session(&self, session: Option<SessionId>) {
        let id = serde_json::to_value(&session).unwrap_or_default();
        self.shared.set_state(&self.shared.placed(SESSION), id);
        self.shared.session.send_replace(session);
    }

    fn show_message(&self, session: SessionId, seq: Seq) {
        // An error means that no conversation listens.
        let _ = self.shared.messages.send((session.clone(), seq));
        self.show_session(Some(session));
    }

    fn shown_messages(&self) -> broadcast::Receiver<(SessionId, Seq)> {
        self.shared.messages.subscribe()
    }

    fn show_job(&self, job: String) {
        let _ = self.shared.jobs.send(job);
        self.reveal("tasks");
    }

    fn shown_jobs(&self) -> broadcast::Receiver<String> {
        self.shared.jobs.subscribe()
    }

    fn reveal(&self, name: &str) {
        let name = name.to_string();
        self.ui.send(move |cx| {
            window::update(cx, |shell, window, cx| shell.reveal(&name, window, cx));
        });
    }

    fn insert(&self, session: Option<SessionId>, item: Insert) {
        // An error means that no conversation listens.
        let _ = self.shared.inserts.send((session, item));
    }

    fn inserts(&self) -> broadcast::Receiver<(Option<SessionId>, Insert)> {
        self.shared.inserts.subscribe()
    }

    fn prefs(&self) -> watch::Receiver<Prefs> {
        self.shared.prefs.subscribe()
    }

    fn set_prefs(&self, prefs: Prefs) {
        self.shared.set_prefs(prefs);
    }

    fn model(&self) -> watch::Receiver<ModelChoice> {
        self.shared.model.subscribe()
    }

    fn set_model(&self, choice: ModelChoice) {
        self.shared.model.send_if_modified(|now| {
            let is_new = *now != choice;
            *now = choice;
            is_new
        });
    }

    fn state(&self, key: &str) -> Option<Value> {
        self.shared.state(&self.shared.placed(key))
    }

    fn set_state(&self, key: &str, value: Value) {
        self.shared.set_state(&self.shared.placed(key), value);
    }

    fn place(&self) -> watch::Receiver<String> {
        self.shared.place.subscribe()
    }

    fn machine(&self) -> String {
        self.shared.machine()
    }

    fn alert(&self, alert: Alert) {
        self.ui.send(move |cx| {
            window::update(cx, |shell, window, cx| shell.alert(alert, window, cx));
        });
    }

    fn commands(&self) -> watch::Receiver<Vec<Contribution>> {
        self.shared.commands.subscribe()
    }

    fn run_command(&self, id: &ContributionId) {
        let id = id.clone();
        self.ui.send(move |cx| {
            window::update(cx, |shell, _, cx| shell.run_command(&id, cx));
        });
    }
}

impl ViewHost for Host {
    fn workspace(&self) -> watch::Receiver<String> {
        self.shared.workspace.subscribe()
    }

    fn add_view(
        &self,
        ctx: &Context,
        slot: Slot,
        info: ViewInfo,
        view: ViewFactory,
    ) -> mh_core::Result<ContributionId> {
        let id = new_id();
        let (released, is_released) = oneshot::channel();
        let (plugin, new) = (plugin(ctx), id.clone());
        self.ui.send(move |cx| {
            window::update(cx, |shell, window, cx| {
                let view = view.build(released, window, cx);
                shell.add_view(new, plugin, slot, info, view, cx);
            });
        });
        let undo = ctx.effect({
            let (ui, id) = (self.ui.clone(), id.clone());
            async move {
                let _ = ui.run(move |cx| window::remove_view(cx, &id)).await;
                // Without a window, the factory was dropped, and `released` with it.
                let _ = ui.unless_ended(is_released).await;
                // The main thread drops the view after that message.
                let _ = ui.run(|_| ()).await;
            }
        });
        if undo.is_err() {
            let id = id.clone();
            self.ui.send(move |cx| window::remove_view(cx, &id));
        }
        undo.map(|()| id)
    }

    fn set_badge(&self, name: &str, badge: Badge) {
        let name = name.to_string();
        self.ui.send(move |cx| {
            window::update(cx, |shell, _, cx| shell.set_badge(name, badge, cx));
        });
    }
}
