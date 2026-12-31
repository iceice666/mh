//! The model, the context, the cost and the connection in the status bar.

mod servers;
mod status;

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use contract_agent::{AgentError, AgentService, ModelInfo, SessionId, SessionItem, Timestamp};
use contract_remote::{ConnectionsWatch, LinkChanged, LinkState, LinkWatch};
use contract_ui::{Slot, UiShell};
use gpui::{
    AsyncApp, Context, Div, ElementId, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, Role, Stateful, StatefulInteractiveElement as _, Styled as _, Task, WeakEntity, Window,
    div,
};
use gpui_component::{ActiveTheme as _, h_flex};
use mh_core::{Manifest, Plugin, async_trait};
use tokio::sync::{mpsc, watch};
use ui_native_api::{Followed, ViewFactory, ViewHost, ViewInfo, follow, on_runtime};

use crate::servers::Servers;
use crate::status::Status;

pub struct UiStatus;

#[async_trait]
impl Plugin for UiStatus {
    fn manifest(&self) -> Manifest {
        Manifest::new("ui-status")
            .requires::<dyn AgentService>()
            .requires::<dyn UiShell>()
            .requires::<dyn ViewHost>()
    }

    async fn apply(&self, ctx: mh_core::Context) -> anyhow::Result<()> {
        let agent = ctx.require::<dyn AgentService>()?;
        let shell = ctx.require::<dyn UiShell>()?;
        let views = ctx.require::<dyn ViewHost>()?;
        // Without a remote agent nobody answers, and there is no connection to show.
        let (answer, mut link) = mpsc::unbounded_channel();
        ctx.emit(LinkWatch { answer }).await;
        let link = link.try_recv().ok();
        let for_view = ctx.clone();
        let view = ViewFactory::new(move |_, cx| {
            StatusBar::new(for_view, agent, shell.session(), link, cx)
        });
        let info = ViewInfo::new("status", "Status");
        views.add_view(&ctx, Slot::Statusbar, info, view)?;

        // The servers that the client knows. Without a remote agent there are none.
        let (answer, mut answers) = mpsc::unbounded_channel();
        ctx.emit(ConnectionsWatch { answer }).await;
        if let Ok(servers) = answers.try_recv() {
            let plugin = ctx.clone();
            let page =
                ViewFactory::new(move |window, cx| Servers::new(plugin, servers, window, cx));
            let info = ViewInfo::new(servers::PAGE, "Connections").in_group("Agent");
            views.add_view(&ctx, Slot::Settings, info, page)?;
        }
        Ok(())
    }
}

struct StatusBar {
    plugin: mh_core::Context,
    agent: Arc<dyn AgentService>,
    status: Status,
    link: Option<LinkChanged>,
    /// Reads the events of the session. It ends when it is replaced.
    _follow: Option<Task<()>>,
    _models: Task<()>,
    _session: Task<()>,
    _link: Option<Task<()>>,
    /// Draws the time of a running turn again.
    _tick: Task<()>,
}

fn now() -> Timestamp {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Timestamp(since.as_millis() as u64)
}

/// Calls `change` with the value now, and again after each change.
async fn each<T: Clone, V: 'static>(
    mut value: watch::Receiver<T>,
    view: WeakEntity<V>,
    cx: &mut AsyncApp,
    change: impl Fn(&mut V, T, &mut Context<V>),
) {
    loop {
        let new = value.borrow_and_update().clone();
        let changed = view.update(cx, |view, cx| {
            change(view, new, cx);
            cx.notify();
        });
        if changed.is_err() || value.changed().await.is_err() {
            return;
        }
    }
}

impl StatusBar {
    fn new(
        plugin: mh_core::Context,
        agent: Arc<dyn AgentService>,
        session: watch::Receiver<Option<SessionId>>,
        link: Option<watch::Receiver<LinkChanged>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let session = cx.spawn(async move |this, cx| each(session, this, cx, Self::show).await);
        let link = link.map(|link| {
            let set = |this: &mut Self, link, _: &mut Context<Self>| this.link = Some(link);
            cx.spawn(async move |this, cx| each(link, this, cx, set).await)
        });
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let ticked = this.update(cx, |this: &mut Self, cx| {
                    if this.status.is_busy() {
                        cx.notify();
                    }
                });
                if ticked.is_err() {
                    return;
                }
            }
        });
        Self {
            plugin,
            agent,
            status: Status::default(),
            link: None,
            _follow: None,
            _models: Task::ready(()),
            _session: session,
            _link: link,
            _tick: tick,
        }
    }

    fn show(&mut self, session: Option<SessionId>, cx: &mut Context<Self>) {
        self.status = Status::default();
        self._follow = session.map(|session| {
            let agent = self.agent.clone();
            let mut items = follow(&self.plugin, move || {
                let (agent, session) = (agent.clone(), session.clone());
                async move { agent.subscribe(session, None).await }
            });
            cx.spawn(async move |this, cx| {
                let mut batch: Vec<Followed<SessionItem, AgentError>> = Vec::new();
                while items.recv_many(&mut batch, 512).await > 0 {
                    let read = this.update(cx, |this: &mut Self, cx| {
                        let mut is_new = false;
                        for item in batch.drain(..) {
                            is_new |= this.status.apply(item);
                        }
                        // Not for the text of the model.
                        if is_new {
                            cx.notify();
                        }
                    });
                    if read.is_err() {
                        return;
                    }
                }
            })
        });
        // For the size of the context.
        let agent = self.agent.clone();
        let models = on_runtime(&self.plugin, async move { agent.list_models().await });
        self._models = cx.spawn(async move |this, cx| {
            if let Ok(Ok(models)) = models.await {
                let set = |this: &mut Self, models: Vec<ModelInfo>| this.status.models = models;
                let _ = this.update(cx, |this, cx| {
                    set(this, models);
                    cx.notify();
                });
            }
        });
    }
}

fn part(id: impl Into<ElementId>, text: String) -> Stateful<Div> {
    let part = div().id(id).role(Role::Status).aria_label(text.clone());
    part.child(text)
}

impl Render for StatusBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let link = self.link.as_ref().map(status::link);
        let color = match self.link.as_ref().map(|link| &link.state) {
            None | Some(LinkState::Connected) => cx.theme().muted_foreground,
            Some(_) => cx.theme().danger,
        };
        h_flex()
            .gap_4()
            .children(link.map(|link| part("link", link).text_color(color)))
            .children(
                self.status
                    .parts(now())
                    .into_iter()
                    .enumerate()
                    .map(|(i, text)| part(i, text)),
            )
    }
}
