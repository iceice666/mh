//! The panel: the steps of the plan, and below them the tasks for other agents.

use std::collections::HashMap;
use std::sync::Arc;

use contract_agent::{
    AgentError, AgentService, SessionId, SessionInfo, SessionItem, SessionListItem, SessionState,
};
use contract_ui::UiShell;
use gpui::{
    AnyElement, Context, Div, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window, div,
};
use gpui_component::{h_flex, v_flex};
use tokio::sync::mpsc;
use ui_native_api::look::{self, Busy, IconName, colors, dot, icon, u};
use ui_native_api::{Badge, Followed, ViewHost, follow};

use crate::VIEW;
use crate::plan::{Status, Step, Work};

type Sessions = mpsc::Receiver<Followed<SessionListItem, AgentError>>;

pub struct Tasks {
    plugin: mh_core::Context,
    agent: Arc<dyn AgentService>,
    shell: Arc<dyn UiShell>,
    views: Arc<dyn ViewHost>,
    session: Option<SessionId>,
    work: Work,
    /// What the list of the sessions says about the sessions of the tasks.
    known: HashMap<SessionId, SessionInfo>,
    _tasks: [Task<()>; 2],
    /// Reads the events of the session. It ends when it is replaced.
    _follow: Option<Task<()>>,
}

impl Tasks {
    pub fn new(
        plugin: mh_core::Context,
        agent: Arc<dyn AgentService>,
        shell: Arc<dyn UiShell>,
        views: Arc<dyn ViewHost>,
        mut sessions: Sessions,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut shown = shell.session();
        let follow_session = cx.spawn(async move |this, cx| {
            loop {
                let id = shown.borrow_and_update().clone();
                let set = this.update(cx, |this: &mut Self, cx| this.show(id, cx));
                if set.is_err() || shown.changed().await.is_err() {
                    return;
                }
            }
        });
        let list = cx.spawn(async move |this, cx| {
            while let Some(item) = sessions.recv().await {
                let taken = this.update(cx, |this: &mut Self, cx| {
                    match item {
                        Followed::Item(SessionListItem::Session(info)) => {
                            this.known.insert(info.id.clone(), info);
                        }
                        Followed::Item(SessionListItem::Removed(id)) => {
                            drop(this.known.remove(&id))
                        }
                        _ => return,
                    }
                    cx.notify();
                });
                if taken.is_err() {
                    return;
                }
            }
        });
        Self {
            plugin,
            agent,
            shell,
            views,
            session: None,
            work: Work::default(),
            known: HashMap::new(),
            _tasks: [follow_session, list],
            _follow: None,
        }
    }

    /// Another session is on the screen: its plan is read from its start.
    fn show(&mut self, session: Option<SessionId>, cx: &mut Context<Self>) {
        self.session = session.clone();
        self.work = Work::default();
        self.count();
        self._follow = session.map(|session| {
            let agent = self.agent.clone();
            let mut items = follow(&self.plugin, move || {
                let (agent, session) = (agent.clone(), session.clone());
                async move { agent.subscribe(session, None).await }
            });
            cx.spawn(async move |this, cx| {
                while let Some(item) = items.recv().await {
                    let taken = this.update(cx, |this: &mut Self, cx| match item {
                        // The stream starts again: so does the plan.
                        Followed::Start => {
                            this.work = Work::default();
                            this.count();
                            cx.notify();
                        }
                        Followed::Item(SessionItem::Durable { event, .. })
                            if this.work.apply(&event) =>
                        {
                            this.count();
                            cx.notify();
                        }
                        _ => {}
                    });
                    if taken.is_err() {
                        return;
                    }
                }
            })
        });
        cx.notify();
    }

    /// Says next to the title of the view how many tasks run.
    fn count(&self) {
        let running = self.work.tasks.iter().filter(|task| task.end.is_none());
        let badge = Badge {
            count: running.count(),
            lines: None,
        };
        self.views.set_badge(VIEW, badge);
    }

    /// Whether a turn of the session runs. A plan can have a step in progress when its
    /// turn has ended.
    fn is_working(&self) -> bool {
        let info = self.session.as_ref().and_then(|id| self.known.get(id));
        info.is_some_and(|info| info.state != SessionState::Idle)
    }

    fn step(&self, at: usize, step: &Step, cx: &Context<Self>) -> AnyElement {
        let c = colors(cx);
        let text = div()
            .flex_1()
            .min_w_0()
            .child(SharedString::from(step.text.clone()));
        let (sign, text) = match step.status {
            Status::Done => (
                icon(IconName::Check, 13.)
                    .text_color(c.green)
                    .into_any_element(),
                text.text_color(c.muted),
            ),
            Status::InProgress => (
                match self.is_working() {
                    true => Busy::new(("busy", at), 13.).into_any_element(),
                    false => icon(IconName::CircleDashed, 13.)
                        .text_color(c.blue)
                        .into_any_element(),
                },
                text.font_weight(FontWeight::MEDIUM),
            ),
            Status::Pending => (
                icon(IconName::Circle, 12.)
                    .text_color(c.faint)
                    .into_any_element(),
                text,
            ),
        };
        // In the middle of the first line of the text.
        let place = h_flex().flex_none().w(u(13.)).h(u(19.5)).justify_center();
        h_flex()
            .id(("step", at))
            .role(Role::ListItem)
            .aria_label(format!("{}: {}", step.status.text(), step.text))
            .w_full()
            .items_start()
            .gap(u(8.))
            .child(place.child(sign))
            .child(text)
            .into_any_element()
    }

    fn task(&self, at: usize, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let task = &self.work.tasks[at];
        let known = self.known.get(&task.session);
        let title = known
            .map(|info| info.title.trim())
            .filter(|title| !title.is_empty());
        let title = title.unwrap_or("A task").to_string();
        let (state, sign) = match (&task.end, known.map(|info| info.state)) {
            (Some(end), _) => {
                let sign = match end.as_str() {
                    "done" => icon(IconName::Check, 13.).text_color(c.green),
                    "failed" => icon(IconName::X, 13.).text_color(c.red),
                    _ => icon(IconName::Minus, 13.).text_color(c.muted),
                };
                (end.as_str(), sign.into_any_element())
            }
            (None, Some(SessionState::WaitingApproval | SessionState::WaitingAnswer)) => {
                ("waits for you", dot(8., c.amber).into_any_element())
            }
            (None, _) => ("running", Busy::new(("task", at), 12.).into_any_element()),
        };
        let id = task.session.clone();
        let open = cx.listener(move |this: &mut Self, _, _, _| {
            this.shell.show_session(Some(id.clone()));
        });
        let content = h_flex()
            .w_full()
            .min_w_0()
            .gap(u(8.))
            .text_size(u(13.))
            .child(h_flex().flex_none().w(u(13.)).justify_center().child(sign))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().child(title.clone()))
                    .child(
                        div()
                            .truncate()
                            .text_size(u(12.))
                            .text_color(c.muted)
                            .child(format!("{} \u{b7} {state}", task.agent)),
                    ),
            )
            .child(icon(IconName::ChevronRight, 13.).text_color(c.muted));
        let label = format!("Task for {}: {title}, {state}", task.agent);
        let row = look::row(("open", at), label, false, content);
        row.h(u(46.))
            .line_height(gpui::relative(1.4))
            .on_click(open)
            .into_any_element()
    }
}

/// A line that only says something. A screen reader gets it too.
fn said(text: &'static str, cx: &Context<Tasks>) -> AnyElement {
    let line = div().id(text).role(Role::Status).aria_label(text);
    let line = line.text_color(colors(cx).muted);
    line.child(text).into_any_element()
}

/// The title of a part of the panel, and a number at its end.
fn heading(name: IconName, text: &'static str, end: Option<String>, cx: &Context<Tasks>) -> Div {
    let end = end.map(|end| div().text_color(colors(cx).muted).child(end));
    h_flex()
        .w_full()
        .gap(u(8.))
        .child(icon(name, 14.))
        .child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child(text))
        .children(end)
}

impl Render for Tasks {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let all = &self.work.steps;
        let done = all.iter().filter(|s| s.status == Status::Done).count();
        let count = (!all.is_empty()).then(|| format!("{done} of {}", all.len()));
        let steps = all.iter().enumerate();
        let mut steps: Vec<_> = steps.map(|(at, step)| self.step(at, step, cx)).collect();
        if steps.is_empty() {
            let text = match self.session {
                Some(_) => "The agent has made no plan in this session.",
                None => "The plan of the agent shows here when the session has started.",
            };
            steps.push(said(text, cx));
        }
        let mut tasks: Vec<AnyElement> = Vec::new();
        for at in 0..self.work.tasks.len() {
            tasks.push(self.task(at, cx));
        }
        let part = || {
            let part = v_flex().w_full().flex_none();
            part.px(u(14.)).py(u(12.)).gap(u(6.))
        };
        // The rows of the tasks have room of their own at the sides.
        let tasks = match tasks.is_empty() {
            true => div().child(said("No task was given to another agent.", cx)),
            false => v_flex().mx(u(-8.)).children(tasks),
        };
        v_flex()
            .id("tasks")
            .role(Role::Group)
            .aria_label("Plan and tasks")
            .size_full()
            .overflow_y_scroll()
            .text_size(u(13.))
            .child(
                part()
                    .border_b_1()
                    .border_color(c.line)
                    .child(heading(IconName::ListChecks, "Plan", count, cx))
                    .children(steps),
            )
            .child(
                part()
                    .child(heading(IconName::Bot, "Tasks", None, cx))
                    .child(tasks),
            )
    }
}
