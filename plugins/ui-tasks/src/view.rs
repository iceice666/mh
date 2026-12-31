//! The panel: the steps of the plan, and below them the tasks for other agents.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use contract_agent::{
    AgentError, AgentService, SessionId, SessionInfo, SessionItem, SessionListItem, SessionState,
    Timestamp,
};
use contract_tools::{JobError, JobId, JobsItem, ShellJobs};
use contract_ui::UiShell;
use gpui::{
    AnyElement, Context, Div, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window, div,
};
use gpui_component::{h_flex, v_flex};
use tokio::sync::mpsc;
use ui_native_api::look::{self, Busy, IconName, colors, dot, icon, u};
use ui_native_api::{Badge, Followed, ViewHost, follow, on_runtime};

use crate::VIEW;
use crate::commands::{self, Command};
use crate::plan::{Status, Step, Work};

type Sessions = mpsc::Receiver<Followed<SessionListItem, AgentError>>;

/// How often the output of the running commands is read.
const POLL: Duration = Duration::from_millis(250);
/// How many lines of a command the panel shows.
const TAIL: usize = 4;

pub struct Tasks {
    plugin: mh_core::Context,
    agent: Arc<dyn AgentService>,
    shell: Arc<dyn UiShell>,
    views: Arc<dyn ViewHost>,
    session: Option<SessionId>,
    work: Work,
    /// What the list of the sessions says about the sessions of the tasks.
    known: HashMap<SessionId, SessionInfo>,
    /// The background commands, when this process or its server has them.
    jobs: Option<Arc<dyn ShellJobs>>,
    commands: Vec<Command>,
    /// Whether the jobs of the server of now are offered.
    jobs_supported: bool,
    /// The job that the user asked to see.
    picked_job: Option<JobId>,
    /// A command that was asked to stop and has not answered yet.
    stopping: Vec<JobId>,
    _tasks: [Task<()>; 2],
    /// Reads the events of the session. It ends when it is replaced.
    _follow: Option<Task<()>>,
    /// Watches the background commands of the session.
    _watch_jobs: Option<Task<()>>,
    _picked: Task<()>,
}

impl Tasks {
    pub fn new(
        plugin: mh_core::Context,
        agent: Arc<dyn AgentService>,
        shell: Arc<dyn UiShell>,
        views: Arc<dyn ViewHost>,
        mut sessions: Sessions,
        jobs: Option<Arc<dyn ShellJobs>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut picked = shell.shown_jobs();
        let picked_job = cx.spawn(async move |this, cx| {
            while let Ok(id) = picked.recv().await {
                let taken = this.update(cx, |this: &mut Self, cx| {
                    this.picked_job = Some(JobId::new(id));
                    cx.notify();
                });
                if taken.is_err() {
                    return;
                }
            }
        });
        let jobs_supported = jobs.is_some();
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
            jobs,
            commands: Vec::new(),
            jobs_supported,
            picked_job: None,
            stopping: Vec::new(),
            _tasks: [follow_session, list],
            _follow: None,
            _watch_jobs: None,
            _picked: picked_job,
        }
    }

    /// Another session is on the screen: its plan is read from its start.
    fn show(&mut self, session: Option<SessionId>, cx: &mut Context<Self>) {
        self.session = session.clone();
        self.work = Work::default();
        self.commands.clear();
        self.stopping.clear();
        self.picked_job = None;
        self.jobs_supported = self.jobs.is_some();
        self.count();
        self._watch_jobs = match (self.jobs.clone(), session.clone()) {
            (Some(jobs), Some(session)) => {
                let plugin = self.plugin.clone();
                let (for_follow, of_session) = (jobs.clone(), session.clone());
                let mut items = follow(&plugin, move || {
                    let (jobs, session) = (for_follow.clone(), of_session.clone());
                    async move { jobs.watch(session).await }
                });
                Some(cx.spawn(async move |this, cx| {
                    loop {
                        let wanted = tokio::select! {
                            item = items.recv() => {
                                let Some(item) = item else { return; };
                                let taken = this.update(cx, |this: &mut Self, cx| this.took_jobs(item, cx));
                                let Ok(wanted) = taken else { return; };
                                wanted
                            }
                            () = cx.background_executor().timer(POLL) => {
                                let taken = this.update(cx, |this: &mut Self, cx| {
                                    let wanted = this.wanted_reads();
                                    if !wanted.is_empty() {
                                        cx.notify();
                                    }
                                    wanted
                                });
                                let Ok(wanted) = taken else { return; };
                                wanted
                            }
                        };
                        if wanted.is_empty() {
                            continue;
                        }
                        let results = read_all(&plugin, &jobs, &session, wanted).await;
                        let taken = this.update(cx, |this: &mut Self, cx| this.applied(results, cx));
                        if taken.is_err() {
                            return;
                        }
                    }
                }))
            }
            _ => None,
        };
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

    /// Takes what the watch of the background commands sends, and says which outputs
    /// to read from now on.
    fn took_jobs(
        &mut self,
        item: Followed<JobsItem, JobError>,
        cx: &mut Context<Self>,
    ) -> Vec<(JobId, u64)> {
        match item {
            Followed::Start => Vec::new(),
            Followed::Failed(error) => {
                if matches!(error, JobError::NotExported(_) | JobError::NotFound) {
                    self.jobs_supported = false;
                }
                cx.notify();
                Vec::new()
            }
            Followed::Item(JobsItem::Snapshot(list)) => {
                self.commands = commands::snapshot(&self.commands, list);
                self.jobs_supported = true;
                self.stopping.retain(|id| {
                    self.commands
                        .iter()
                        .any(|row| row.info.id == *id && row.is_active())
                });
                cx.notify();
                self.commands
                    .iter()
                    .map(|row| (row.info.id.clone(), row.cursor))
                    .collect()
            }
            Followed::Item(JobsItem::Changed(info)) => {
                let id = info.id.clone();
                commands::changed(&mut self.commands, info);
                self.jobs_supported = true;
                cx.notify();
                self.commands
                    .iter()
                    .filter(|row| row.info.id == id)
                    .map(|row| (row.info.id.clone(), row.cursor))
                    .collect()
            }
            Followed::Item(JobsItem::Removed(id)) => {
                commands::removed(&mut self.commands, &id);
                self.stopping.retain(|other| *other != id);
                if self.picked_job.as_ref() == Some(&id) {
                    self.picked_job = None;
                }
                cx.notify();
                Vec::new()
            }
        }
    }

    /// The outputs that have to be read for the commands that still run.
    fn wanted_reads(&self) -> Vec<(JobId, u64)> {
        self.commands
            .iter()
            .filter(|row| row.is_active())
            .map(|row| (row.info.id.clone(), row.cursor))
            .collect()
    }

    fn applied(
        &mut self,
        results: Vec<(JobId, Result<contract_tools::JobRead, JobError>)>,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut changed = false;
        for (id, result) in results {
            match result {
                Ok(read) => {
                    changed |= commands::apply_read(&mut self.commands, &id, &read);
                }
                Err(JobError::NotFound) => {
                    changed |= commands::removed(&mut self.commands, &id);
                }
                Err(JobError::NotExported(_)) => {
                    self.jobs_supported = false;
                    changed = true;
                }
                Err(_) => {}
            }
            let ended = self
                .commands
                .iter()
                .any(|row| row.info.id == id && !row.is_active());
            if ended {
                self.stopping.retain(|other| *other != id);
            }
        }
        self.stopping
            .retain(|id| self.commands.iter().any(|row| row.info.id == *id));
        if changed {
            cx.notify();
        }
        changed
    }

    /// Asks the agent to stop a background command. The user does not need the model
    /// for that.
    fn stop(&mut self, id: JobId, cx: &mut Context<Self>) {
        let (Some(jobs), Some(session)) = (self.jobs.clone(), self.session.clone()) else {
            return;
        };
        if self.stopping.contains(&id) {
            return;
        }
        self.stopping.push(id.clone());
        cx.notify();
        let shell = self.shell.clone();
        let stop_id = id.clone();
        let done = on_runtime(
            &self.plugin,
            async move { jobs.stop(session, stop_id).await },
        );
        cx.spawn(async move |this, cx| {
            let result = done
                .await
                .unwrap_or_else(|_| Err(JobError::Internal("the plugin stopped".into())));
            let _ = this.update(cx, |this: &mut Self, cx| {
                match result {
                    Ok(info) => {
                        this.stopping.retain(|other| *other != id);
                        commands::changed(&mut this.commands, info);
                    }
                    Err(error) => {
                        this.stopping.retain(|other| *other != id);
                        shell.notify(format!("The command was not stopped: {error}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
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

    fn job(&self, at: usize, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let row = &self.commands[at];
        let info = &row.info;
        let command = info.command.lines().next().unwrap_or_default().to_string();
        let is_active = row.is_active();
        let end = info.ended_at.unwrap_or_else(Timestamp::now);
        let seconds = end.0.saturating_sub(info.started_at.0) / 1000;
        let took = format!("{}:{:02}", seconds / 60, seconds % 60);
        let status = format!("{} \u{b7} {took}", info.state_text());
        let picked = self.picked_job.as_ref() == Some(&info.id);
        let tail = row.tail(TAIL);
        let stop = (is_active && !self.stopping.contains(&info.id)).then(|| {
            let id = info.id.clone();
            let stop = cx.listener(move |this: &mut Self, _, _, cx| this.stop(id.clone(), cx));
            look::small_button(("stop-job", at), "Stop")
                .accessibility_label(format!("Stop job {}", info.id))
                .on_click(stop)
        });
        let head = h_flex()
            .w_full()
            .min_w_0()
            .gap(u(8.))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(u(2.))
                    .child(div().truncate().child(command.clone()))
                    .child(
                        div()
                            .truncate()
                            .text_size(u(12.))
                            .text_color(match is_active {
                                true => c.blue,
                                false => c.muted,
                            })
                            .child(status.clone()),
                    ),
            )
            .children(stop);
        let tail = (!tail.is_empty()).then(|| {
            div()
                .w_full()
                .px(u(8.))
                .py(u(4.))
                .rounded(u(5.))
                .bg(c.panel)
                .text_size(u(12.))
                .text_color(c.soft)
                .child(SharedString::from(tail.clone()))
        });
        let label = format!(
            "{} {}: {command}, {status}",
            match picked {
                true => "Selected job",
                false => "Job",
            },
            info.id
        );
        let mut row_box = v_flex()
            .id(("job", at))
            .role(Role::ListItem)
            .aria_label(label)
            .w_full()
            .min_w_0()
            .gap(u(4.))
            .px(u(8.))
            .py(u(6.))
            .rounded(u(8.));
        if picked {
            row_box = row_box.bg(c.picked);
        }
        row_box.child(head).children(tail).into_any_element()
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

/// Reads the output of the commands, one after the other. `on_runtime` runs each
/// call as a task of the plugin, because the Services need tokio.
async fn read_all(
    plugin: &mh_core::Context,
    jobs: &Arc<dyn ShellJobs>,
    session: &SessionId,
    wanted: Vec<(JobId, u64)>,
) -> Vec<(JobId, Result<contract_tools::JobRead, JobError>)> {
    let mut results = Vec::new();
    for (id, cursor) in wanted {
        let (jobs, session, of_id) = (jobs.clone(), session.clone(), id.clone());
        let done = on_runtime(
            plugin,
            async move { jobs.read(session, of_id, cursor).await },
        );
        let result = done
            .await
            .unwrap_or_else(|_| Err(JobError::Internal("the plugin stopped".into())));
        results.push((id, result));
    }
    results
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
        let active_commands = self.commands.iter().filter(|row| row.is_active()).count();
        let command_rows: Vec<_> = (0..self.commands.len())
            .map(|at| self.job(at, cx))
            .collect();
        let commands = (self.jobs_supported && !command_rows.is_empty()).then(|| {
            let end = (active_commands > 0).then(|| format!("{active_commands} running"));
            v_flex()
                .w_full()
                .flex_none()
                .border_t_1()
                .border_color(c.line)
                .child(
                    part()
                        .child(heading(IconName::Terminal, "Commands", end, cx))
                        .children(command_rows),
                )
        });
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
            .children(commands)
    }
}
