//! The panel: the steps of the plan, and below them the tasks for other agents.

use std::collections::HashMap;
use std::sync::Arc;

use contract_agent::{
    AgentError, AgentService, SessionId, SessionInfo, SessionItem, SessionListItem, SessionState,
};
use contract_ui::UiShell;
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window, div,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use tokio::sync::mpsc;
use ui_native_api::{Followed, follow};

use crate::plan::{Status, Work};

type Sessions = mpsc::Receiver<Followed<SessionListItem, AgentError>>;

pub struct Tasks {
    plugin: mh_core::Context,
    agent: Arc<dyn AgentService>,
    shell: Arc<dyn UiShell>,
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
        mut sessions: Sessions,
        _: &mut Window,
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
                            cx.notify();
                        }
                        Followed::Item(SessionItem::Durable { event, .. })
                            if this.work.apply(&event) =>
                        {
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

    fn task(&self, at: usize, cx: &mut Context<Self>) -> AnyElement {
        let task = &self.work.tasks[at];
        let known = self.known.get(&task.session);
        let title = known
            .map(|info| info.title.trim())
            .filter(|title| !title.is_empty());
        let title = title.unwrap_or("A task").to_string();
        let state = match (&task.end, known.map(|info| info.state)) {
            (Some(end), _) => end.as_str(),
            (None, Some(SessionState::WaitingApproval | SessionState::WaitingAnswer)) => {
                "waits for you"
            }
            (None, _) => "running",
        };
        let id = task.session.clone();
        let open = cx.listener(move |this: &mut Self, _, _, _| {
            this.shell.show_session(Some(id.clone()));
        });
        let muted = cx.theme().muted_foreground;
        Button::new(("task", at))
            .ghost()
            .small()
            .w_full()
            .justify_start()
            .accessibility_label(format!("Task for {}: {title}, {state}", task.agent))
            .on_click(open)
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(div().flex_1().min_w_0().truncate().child(title))
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(muted)
                            .child(task.agent.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(muted)
                            .child(state.to_string()),
                    ),
            )
            .into_any_element()
    }
}

/// A line that only says something. A screen reader gets it too.
fn said(text: &'static str, cx: &Context<Tasks>) -> AnyElement {
    let line = div().id(text).role(Role::Status).aria_label(text);
    let line = line.text_sm().text_color(cx.theme().muted_foreground);
    line.child(text).into_any_element()
}

impl Render for Tasks {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, primary, success) = (theme.muted_foreground, theme.primary, theme.success);
        let heading = |text: &'static str| div().font_weight(gpui::FontWeight::MEDIUM).child(text);
        let mut steps = Vec::new();
        for (at, step) in self.work.steps.iter().enumerate() {
            let (sign, word) = step.status.shown();
            let color = match step.status {
                Status::Pending => muted,
                Status::InProgress => primary,
                Status::Done => success,
            };
            let line = h_flex()
                .id(("step", at))
                .role(Role::ListItem)
                .aria_label(format!("{word}: {}", step.text))
                .gap_2()
                .items_start()
                .text_sm()
                .child(div().flex_none().text_color(color).child(sign))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(SharedString::from(step.text.clone())),
                );
            steps.push(line.into_any_element());
        }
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
        if tasks.is_empty() {
            tasks.push(said("No task was given to another agent.", cx));
        }
        v_flex()
            .id("tasks")
            .role(Role::Group)
            .aria_label("Plan and tasks")
            .size_full()
            .gap_2()
            .p_2()
            .overflow_y_scroll()
            .child(heading("Plan"))
            .children(steps)
            .child(heading("Tasks").pt_2())
            .children(tasks)
    }
}
