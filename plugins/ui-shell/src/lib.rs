//! The window. It shows the views of the other plugins, their commands and their status
//! items, also those from the side of the agent.

mod commands;
mod window;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use contract_session::SessionId;
use contract_ui::{
    Action, Contribution, ContributionId, DataContribution, OnAction, Slot, UiError, UiFeed,
    UiShell,
};
use futures_util::StreamExt as _;
use gpui::App;
use mh_core::{Context, Manifest, Plugin, async_trait};
use tokio::sync::{mpsc, oneshot, watch};
use ui_native_api::{UiThread, ViewFactory, ViewHost};
use uuid::Uuid;

use crate::commands::Side;

/// Before the feed is asked for again.
const RETRY: Duration = Duration::from_secs(2);

pub struct UiShellPlugin {
    ui: UiThread,
    closed: mpsc::UnboundedSender<()>,
}

impl UiShellPlugin {
    /// `closed` gets a message when the user closes the window. The host should stop
    /// then.
    pub fn new(ui: UiThread, closed: mpsc::UnboundedSender<()>) -> Self {
        Self { ui, closed }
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

        let (invoke, invoked) = mpsc::unbounded_channel();
        let session = watch::Sender::new(None);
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
        let (closed, current) = (self.closed.clone(), session.subscribe());
        let open = |cx: &mut App| window::open(invoke, current, closed, released, cx);
        ui.run_task(open).await??;

        let host = Arc::new(Host {
            ui,
            session,
            actions: Arc::default(),
        });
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
    session: watch::Sender<Option<SessionId>>,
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
        self.session.subscribe()
    }

    fn show_session(&self, session: Option<SessionId>) {
        self.session.send_replace(session);
    }
}

impl ViewHost for Host {
    fn add_view(
        &self,
        ctx: &Context,
        slot: Slot,
        view: ViewFactory,
    ) -> mh_core::Result<ContributionId> {
        let id = new_id();
        let (released, is_released) = oneshot::channel();
        let (plugin, new) = (plugin(ctx), id.clone());
        self.ui.send(move |cx| {
            window::update(cx, |shell, window, cx| {
                let view = view.build(released, window, cx);
                shell.add_view(new, plugin, slot, view, cx);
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
}
