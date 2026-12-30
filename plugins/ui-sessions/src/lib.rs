//! The list of the sessions. It stays up to date by itself.

mod list;

use std::sync::Arc;

use contract_agent::{AgentError, AgentService, SessionId, SessionListItem, SessionState};
use contract_ui::{Slot, UiShell};
use gpui::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _, Task,
    Window, div, prelude::FluentBuilder as _, uniform_list,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{ActiveTheme as _, Selectable as _, Sizable as _, h_flex, v_flex};
use mh_core::{Manifest, Plugin, async_trait};
use tokio::sync::mpsc;
use ui_native_api::{Followed, ViewFactory, ViewHost, follow};

use crate::list::List;

pub struct UiSessions;

#[async_trait]
impl Plugin for UiSessions {
    fn manifest(&self) -> Manifest {
        Manifest::new("ui-sessions")
            .requires::<dyn AgentService>()
            .requires::<dyn UiShell>()
            .requires::<dyn ViewHost>()
    }

    async fn apply(&self, ctx: mh_core::Context) -> anyhow::Result<()> {
        let agent = ctx.require::<dyn AgentService>()?;
        let shell = ctx.require::<dyn UiShell>()?;
        let views = ctx.require::<dyn ViewHost>()?;
        let items = follow(&ctx, move || {
            let agent = agent.clone();
            async move { agent.watch_sessions().await }
        });
        let view = ViewFactory::new(move |_, cx| Sessions::new(items, shell, cx));
        views.add_view(&ctx, Slot::SidebarLeft, view)?;
        Ok(())
    }
}

type Items = mpsc::Receiver<Followed<SessionListItem, AgentError>>;

struct Sessions {
    shell: Arc<dyn UiShell>,
    list: List,
    current: Option<SessionId>,
    error: Option<String>,
    _follow: Task<()>,
    _current: Task<()>,
}

impl Sessions {
    fn new(mut items: Items, shell: Arc<dyn UiShell>, cx: &mut Context<Self>) -> Self {
        let read = cx.spawn(async move |this, cx| {
            let mut batch = Vec::new();
            while items.recv_many(&mut batch, 512).await > 0 {
                let applied = this.update(cx, |this: &mut Self, cx| {
                    batch.drain(..).for_each(|item| this.apply(item));
                    this.list.sort();
                    cx.notify();
                });
                if applied.is_err() {
                    return;
                }
            }
        });
        let mut session = shell.session();
        let current = cx.spawn(async move |this, cx| {
            loop {
                let id = session.borrow_and_update().clone();
                let shown = this.update(cx, |this: &mut Self, cx| {
                    this.current = id;
                    cx.notify();
                });
                if shown.is_err() || session.changed().await.is_err() {
                    return;
                }
            }
        });
        Self {
            shell,
            list: List::default(),
            current: None,
            error: None,
            _follow: read,
            _current: current,
        }
    }

    fn apply(&mut self, item: Followed<SessionListItem, AgentError>) {
        match item {
            Followed::Start => {
                self.error = None;
                self.list.start();
            }
            Followed::Failed(error) => self.error = Some(error.to_string()),
            Followed::Item(SessionListItem::Session(session)) => self.list.set(session),
            Followed::Item(SessionListItem::SnapshotEnd) => self.list.end(),
        }
    }

    fn row(&self, at: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let session = &self.list.sessions()[at];
        let theme = cx.theme();
        let color = match session.state {
            SessionState::Idle => theme.transparent,
            SessionState::Running => theme.primary,
            SessionState::WaitingApproval => theme.warning,
        };
        let id = session.id.clone();
        let title = list::title(session);
        let name = match session.state {
            SessionState::Idle => title.clone(),
            SessionState::Running => format!("{title}, running"),
            SessionState::WaitingApproval => format!("{title}, waits for you"),
        };
        let show = cx.listener(move |this: &mut Self, _, _, _| {
            this.shell.show_session(Some(id.clone()));
        });
        Button::new(("session", at))
            .ghost()
            .small()
            .w_full()
            .justify_start()
            .selected(self.current.as_ref() == Some(&session.id))
            .accessibility_label(name)
            .on_click(show)
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .when(session.parent.is_some(), |row| row.pl_4())
                    .child(div().size_2().flex_none().rounded_full().bg(color))
                    .child(div().flex_1().min_w_0().truncate().child(title)),
            )
    }
}

impl Render for Sessions {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let new = cx.listener(|this: &mut Self, _, _, _| this.shell.show_session(None));
        let rows = cx.processor(|this: &mut Self, range: std::ops::Range<usize>, _, cx| {
            range.map(|at| this.row(at, cx)).collect::<Vec<_>>()
        });
        let list = uniform_list("sessions", self.list.sessions().len(), rows);
        v_flex()
            .id("ui-sessions")
            .size_full()
            .gap_1()
            .p_2()
            .child(
                Button::new("new")
                    .label("New session")
                    .outline()
                    .small()
                    .selected(self.current.is_none())
                    .on_click(new),
            )
            .children(self.error.clone().map(|error| {
                let line = div().text_sm().text_color(cx.theme().danger);
                line.child(error)
            }))
            .child(list.flex_1().min_h_0())
    }
}
