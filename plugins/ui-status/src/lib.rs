//! The model, the context, the cost and the connection in the status bar.

mod servers;
mod status;

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use contract_agent::{AgentError, AgentService, ModelInfo, SessionId, SessionItem, Timestamp};
use contract_remote::{ConnectionsWatch, LinkChanged, LinkState, LinkWatch};
use contract_ui::{ModelChoice, Slot, UiShell};
use gpui::{
    AsyncApp, Context, Div, InteractiveElement as _, IntoElement, ParentElement as _, Render, Role,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    WeakEntity, Window, div,
};
use gpui_component::h_flex;
use mh_core::{Manifest, Plugin, async_trait};
use tokio::sync::{mpsc, oneshot, watch};
use ui_native_api::look::{colors, dot, u};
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
        // The main thread makes the views in this order.
        let (first, of) = oneshot::channel();
        let view = ViewFactory::new(move |_, cx: &mut Context<StatusBar>| {
            let _ = first.send(cx.weak_entity());
            StatusBar::new(for_view, agent, &shell, link, cx)
        });
        let info = ViewInfo::new("status", "Status");
        views.add_view(&ctx, Slot::Statusbar, info, view)?;
        let view = ViewFactory::new(move |_, cx| Used::new(of, cx));
        let info = ViewInfo::new("status.used", "Used").at_end();
        views.add_view(&ctx, Slot::Statusbar, info, view)?;

        // The servers that the client knows. Without a remote agent there are none.
        let (answer, mut answers) = mpsc::unbounded_channel();
        ctx.emit(ConnectionsWatch { answer }).await;
        if let Ok(servers) = answers.try_recv() {
            let (plugin, host) = (ctx.clone(), views.clone());
            let page =
                ViewFactory::new(move |window, cx| Servers::new(plugin, servers, host, window, cx));
            let info = ViewInfo::new(servers::PAGE, "Connections").in_group("Machines");
            views.add_view(&ctx, Slot::Settings, info, page)?;
        }
        Ok(())
    }
}

/// The left end of the bar: the connection, and what the session does.
struct StatusBar {
    plugin: mh_core::Context,
    agent: Arc<dyn AgentService>,
    status: Status,
    /// The window shows the start of a new session.
    is_new: bool,
    /// The model that a new session starts with, when the user chose one.
    next: Option<String>,
    /// The agent is on a server.
    is_remote: bool,
    link: Option<LinkChanged>,
    /// Reads the events of the session. It ends when it is replaced.
    _follow: Option<Task<()>>,
    _models: Task<()>,
    _session: Task<()>,
    _next: Task<()>,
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
        shell: &Arc<dyn UiShell>,
        link: Option<watch::Receiver<LinkChanged>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (session, next) = (shell.session(), shell.model());
        let session = cx.spawn(async move |this, cx| each(session, this, cx, Self::show).await);
        let next = cx.spawn(async move |this, cx| {
            let set = |this: &mut Self, next: ModelChoice, _: &mut Context<Self>| {
                this.next = next.model;
            };
            each(next, this, cx, set).await;
        });
        let is_remote = link.is_some();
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
            is_new: true,
            next: None,
            is_remote,
            link: None,
            _follow: None,
            _models: Task::ready(()),
            _session: session,
            _next: next,
            _link: link,
            _tick: tick,
        }
    }

    /// The model and what the session has used, from left to right. A new session has
    /// only the model.
    fn used(&self) -> Vec<String> {
        match self.is_new {
            true => self.next.iter().cloned().collect(),
            false => self.status.used(),
        }
    }

    fn show(&mut self, session: Option<SessionId>, cx: &mut Context<Self>) {
        self.status = Status::default();
        self.is_new = session.is_none();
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

fn part(id: impl Into<SharedString>, text: String) -> Stateful<Div> {
    let part = div().id(id.into()).role(Role::Status);
    part.aria_label(text.clone()).child(text)
}

impl Render for StatusBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let link = match &self.link {
            Some(link) => {
                let color = match link.state {
                    LinkState::Connected => c.green,
                    LinkState::Reconnecting { .. } => c.amber,
                    LinkState::Incompatible { .. } => c.red,
                };
                Some((status::link(link), color))
            }
            None if self.is_remote => None,
            None => Some(("Connected \u{b7} local agent".to_string(), c.green)),
        };
        let link = link.map(|(text, color)| {
            // The reason of a lost connection can be long.
            let text = part("link", text).min_w_0().truncate();
            let dot = dot(7., color);
            h_flex().min_w_0().gap(u(6.)).child(dot).child(text)
        });
        let doing = self.status.doing(now());
        let doing = doing.map(|text| part("doing", text).flex_none());
        h_flex()
            .min_w_0()
            .gap(u(16.))
            .children(link)
            .children(doing)
    }
}

/// The right end of the bar: the model, and what the session has used. It stands behind
/// the items of the other plugins.
struct Used {
    /// Weak, so that each of the two views can go away before the other one.
    of: Option<WeakEntity<StatusBar>>,
    _changed: Option<Subscription>,
}

impl Used {
    fn new(mut of: oneshot::Receiver<WeakEntity<StatusBar>>, cx: &mut Context<Self>) -> Self {
        let of = of.try_recv().ok();
        let bar = of.as_ref().and_then(WeakEntity::upgrade);
        let changed = bar.map(|bar| cx.observe(&bar, |_, _, cx| cx.notify()));
        Self {
            of,
            _changed: changed,
        }
    }
}

impl Render for Used {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bar = self.of.as_ref().and_then(WeakEntity::upgrade);
        let parts = bar.map(|bar| bar.read(cx).used());
        let parts = parts.unwrap_or_default().into_iter().enumerate();
        let parts = parts.map(|(at, text)| part(format!("used-{at}"), text));
        h_flex().flex_none().gap(u(16.)).children(parts)
    }
}
