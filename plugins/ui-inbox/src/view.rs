use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use contract_agent::{Answer, Reply, SessionState, Timestamp};
use contract_ui::UiShell;
use gpui::{
    App, AppContext as _, Context, Div, Entity, FocusHandle, FontWeight, InteractiveElement as _,
    KeyDownEvent, ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Window, div,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::{ActiveTheme as _, Disableable as _, h_flex, v_flex};
use tokio::sync::watch;
use ui_native_api::look::{
    IconName, button, colors, field, headline, icon, icon_button, radio, row, segment, segments,
    small_button, tick, u,
};
use ui_native_api::{Badge, on_runtime};

use crate::model::{Request, Snapshot};
use crate::queue::{Item, Memory, Page, Queue};
use crate::{Services, platform};

const STATE: &str = "inbox.memory";
const SNOOZE: u64 = 15 * 60 * 1000;

#[derive(Default, Clone, Copy, PartialEq)]
pub struct Summary {
    selected: Option<Page>,
    counts: [usize; 4],
}

pub struct Navigation {
    shell: Arc<dyn UiShell>,
    route: watch::Sender<Page>,
    state: Summary,
    _listen: Task<()>,
}

impl Navigation {
    pub fn new(
        shell: Arc<dyn UiShell>,
        route: watch::Sender<Page>,
        mut updates: watch::Receiver<Summary>,
        cx: &mut Context<Self>,
    ) -> Self {
        let state = *updates.borrow_and_update();
        let listen = cx.spawn(async move |this, cx| {
            while updates.changed().await.is_ok() {
                let state = *updates.borrow_and_update();
                if this
                    .update(cx, |view, cx| {
                        view.state = state;
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            shell,
            route,
            state,
            _listen: listen,
        }
    }
}

impl Render for Navigation {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        let c = colors(cx);
        let mut list = v_flex()
            .w_full()
            .flex_none()
            .gap(u(2.))
            .p(u(9.))
            .border_b_1()
            .border_color(c.line);
        for (at, page) in Page::ALL.into_iter().enumerate() {
            let count = self.state.counts[at];
            let content = h_flex()
                .w_full()
                .gap(u(8.))
                .text_size(u(13.))
                .child(div().text_color(c.accent).child(icon(page.icon(), 16.)))
                .child(div().flex_1().min_w_0().truncate().child(page.label()))
                .children((count > 0).then(|| {
                    div()
                        .text_size(u(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if page == Page::Needs {
                            c.amber_text
                        } else {
                            c.second
                        })
                        .child(count.to_string())
                }));
            list = list.child(
                row(
                    ("activity", at),
                    page.label(),
                    self.state.selected == Some(page),
                    content,
                )
                .on_click(cx.listener(move |view, _, _, _| {
                    view.route.send_replace(page);
                    view.shell.reveal("inbox");
                })),
            );
        }
        list
    }
}

struct Draft {
    input: Entity<InputState>,
    chosen: Vec<usize>,
    _observe: Subscription,
}

pub struct Inbox {
    services: Services,
    snapshot: Snapshot,
    memory: Memory,
    queue: Queue,
    page: Page,
    selected: Option<String>,
    active: bool,
    foreground: bool,
    _activation: Subscription,
    focus: FocusHandle,
    take_focus: bool,
    drafts: HashMap<String, Draft>,
    sending: HashSet<String>,
    summary: watch::Sender<Summary>,
    counts: watch::Sender<(usize, usize)>,
    _listen: Task<()>,
}

enum Decision {
    Permit(Answer),
    Answer(Reply),
}

impl Inbox {
    pub fn new(
        services: Services,
        mut data: watch::Receiver<Snapshot>,
        mut pages: watch::Receiver<Page>,
        summary: watch::Sender<Summary>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (counts, changes) = watch::channel((0, 0));
        platform::start(&services.ctx, services.shell.clone(), changes, cx);
        let mut workspace = services.views.workspace();
        let mut current = services.shell.session();
        let active = *workspace.borrow_and_update() == "inbox";
        let snapshot = data.borrow_and_update().clone();
        let listen = cx.spawn(async move |this, cx| {
            loop {
                let update = tokio::select! {
                    changed = data.changed() => {
                        if changed.is_err() { break; }
                        let snapshot = data.borrow_and_update().clone();
                        this.update(cx, |view, cx| {
                            if view.snapshot.place != snapshot.place {
                                view.memory = view.load();
                                view.page = Page::Needs;
                                view.drafts.clear();
                                view.sending.clear();
                                view.selected = None;
                            }
                            view.snapshot = snapshot;
                            view.refresh(cx);
                        })
                    }
                    changed = pages.changed() => {
                        if changed.is_err() { break; }
                        let page = *pages.borrow_and_update();
                        this.update(cx, |view, cx| view.choose(page, cx))
                    }
                    changed = workspace.changed() => {
                        if changed.is_err() { break; }
                        let active = *workspace.borrow_and_update() == "inbox";
                        this.update(cx, |view, cx| {
                            view.active = active;
                            view.take_focus = active;
                            view.refresh(cx);
                        })
                    }
                    changed = current.changed() => {
                        if changed.is_err() { break; }
                        this.update(cx, |view, cx| view.refresh(cx))
                    }
                };
                if update.is_err() {
                    break;
                }
            }
        });
        let activation = cx.observe_window_activation(window, |view, window, cx| {
            view.foreground = window.is_window_active();
            view.refresh(cx);
        });
        let mut view = Self {
            foreground: window.is_window_active(),
            _activation: activation,
            services,
            snapshot,
            memory: Memory::default(),
            queue: Queue::default(),
            page: Page::Needs,
            selected: None,
            active,
            focus: cx.focus_handle(),
            take_focus: active,
            drafts: HashMap::new(),
            sending: HashSet::new(),
            summary,
            counts,
            _listen: listen,
        };
        view.memory = view.load();
        view.refresh(cx);
        view
    }

    fn load(&self) -> Memory {
        self.services
            .shell
            .state(STATE)
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }

    fn here(&self) -> bool {
        *self.services.shell.place().borrow() == self.snapshot.place
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if !self.here() {
            return;
        }
        self.memory.update(&self.snapshot);
        if self.foreground
            && !self.active
            && let Some(id) = &*self.services.shell.session().borrow()
            && let Some(session) = self.snapshot.sessions.iter().find(|s| s.info.id == *id)
        {
            self.memory.see(session);
        }
        if self.snapshot.ready
            && let Ok(value) = serde_json::to_value(&self.memory)
        {
            self.services.shell.set_state(STATE, value);
        }
        self.queue = Queue::build(&self.snapshot, &self.memory, Timestamp::now().0);
        let rows = self.queue.rows(self.page);
        if !rows.iter().any(|r| Some(&r.key) == self.selected.as_ref()) {
            self.selected = rows.first().map(|r| r.key.clone());
        }
        if self.snapshot.ready
            && !self
                .queue
                .rows(Page::Needs)
                .iter()
                .any(|row| row.request.is_none())
        {
            let pending: HashSet<_> = [Page::Needs, Page::Later]
                .into_iter()
                .flat_map(|p| self.queue.rows(p))
                .map(|r| &r.key)
                .collect();
            self.drafts.retain(|key, _| pending.contains(key));
            self.sending.retain(|key| pending.contains(key));
        }
        let counts = Page::ALL.map(|p| self.queue.rows(p).len());
        let count = counts[0];
        let state = Summary {
            selected: self.active.then_some(self.page),
            counts,
        };
        if *self.summary.borrow() != state {
            self.summary.send_replace(state);
        }
        let pair = (count, self.queue.running);
        if *self.counts.borrow() != pair {
            self.services
                .views
                .set_badge("inbox", Badge { count, lines: None });
            self.counts.send_replace(pair);
        }
        cx.notify();
    }

    fn choose(&mut self, page: Page, cx: &mut Context<Self>) {
        self.page = page;
        self.selected = None;
        self.take_focus = true;
        self.refresh(cx);
    }

    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let rows = self.queue.rows(self.page);
        if rows.is_empty() {
            return;
        }
        let at = rows
            .iter()
            .position(|r| Some(&r.key) == self.selected.as_ref())
            .unwrap_or_default();
        let at = (at as isize + delta).rem_euclid(rows.len() as isize);
        self.selected = Some(rows[at as usize].key.clone());
        self.take_focus = true;
        cx.notify();
    }

    fn open(&mut self, item: &Item, cx: &mut Context<Self>) {
        if !self.here() {
            return;
        }
        self.memory.see(&item.session);
        let id = item.session.info.id.clone();
        match &item.request {
            Some(request) => self.services.shell.show_message(id, request.seq()),
            None => self.services.shell.show_session(Some(id)),
        }
        self.refresh(cx);
    }

    fn submit(&mut self, key: &str, decision: Decision, cx: &mut Context<Self>) {
        let mut place = self.services.shell.place();
        if !self.active
            || *place.borrow() != self.snapshot.place
            || self.page != Page::Needs
            || self.selected.as_deref() != Some(key)
        {
            return;
        }
        let Some(item) = self
            .queue
            .rows(Page::Needs)
            .iter()
            .find(|row| row.key == key)
        else {
            return;
        };
        let Some(request) = item.request.clone() else {
            return;
        };
        if item.session.error.is_some() || !self.sending.insert(key.into()) {
            return;
        }
        let agent = self.services.agent.clone();
        let session = item.session.info.id.clone();
        let result = on_runtime(&self.services.ctx, async move {
            let send = async {
                match (request, decision) {
                    (Request::Approval { id, .. }, Decision::Permit(answer)) => {
                        agent.respond(session, id, answer).await
                    }
                    (Request::Question { id, .. }, Decision::Answer(reply)) => {
                        agent.answer(session, id, reply).await
                    }
                    _ => unreachable!("decision for another kind of request"),
                }
            };
            tokio::select! {
                biased;
                _ = place.changed() => None,
                result = send => Some(result),
            }
        });
        let key = key.to_owned();
        cx.spawn(async move |this, cx| {
            if let Ok(Some(Err(error))) = result.await {
                let _ = this.update(cx, |view, cx| {
                    if view.sending.remove(&key) {
                        view.services
                            .shell
                            .notify(format!("Could not send the decision. {error}"));
                        cx.notify();
                    }
                });
            }
        })
        .detach();
        self.take_focus = true;
        cx.notify();
    }

    fn draft(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> &Draft {
        self.drafts.entry(key.into()).or_insert_with(|| {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Write an answer"));
            let observe = cx.subscribe(&input, |_, _, _: &InputEvent, cx| cx.notify());
            Draft {
                input,
                chosen: Vec::new(),
                _observe: observe,
            }
        })
    }
}

fn age(since: Timestamp) -> String {
    let seconds = Timestamp::now().0.saturating_sub(since.0) / 1000;
    match seconds {
        0..60 => "now".into(),
        60..3600 => format!("{}m", seconds / 60),
        3600..86400 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86400),
    }
}

fn caption(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(u(12.))
        .text_color(colors(cx).second)
        .child(text.into())
}

impl Inbox {
    fn question(
        &mut self,
        item: &Item,
        ask: &contract_agent::Question,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let c = colors(cx);
        let busy = self.sending.contains(&item.key);
        let draft = self.draft(&item.key, window, cx);
        let chosen = draft.chosen.clone();
        let input = draft.input.clone();
        let typed = input.read(cx).value().trim().to_string();
        let mut panel = v_flex().gap(u(8.)).child(
            headline(18., cx)
                .id("question")
                .role(Role::Group)
                .aria_label(ask.text.clone())
                .child(ask.text.clone()),
        );
        for (at, option) in ask.options.iter().enumerate() {
            let key = item.key.clone();
            let multiple = ask.multiple;
            let selected = chosen.contains(&at);
            let mark = if multiple {
                tick(selected, cx)
            } else {
                radio(selected, cx)
            };
            let text = v_flex()
                .flex_1()
                .min_w_0()
                .child(option.label.clone())
                .children(option.description.clone().map(|text| caption(text, cx)));
            let choice = Button::new(("choice", at))
                .w_full()
                .h_auto()
                .p(u(10.))
                .disabled(busy)
                .bg(if selected { c.picked } else { c.ground })
                .border_color(if selected { c.accent } else { c.line })
                .accessibility_label(option.label.clone())
                .child(
                    h_flex()
                        .gap(u(10.))
                        .text_left()
                        .whitespace_normal()
                        .w_full()
                        .child(mark)
                        .child(text),
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    if let Some(draft) = view.drafts.get_mut(&key) {
                        if !multiple {
                            draft.chosen.clear();
                        }
                        if selected {
                            draft.chosen.retain(|&i| i != at);
                        } else {
                            draft.chosen.push(at);
                        }
                        cx.notify();
                    }
                }));
            panel = panel.child(choice);
        }
        let reply = if !typed.is_empty() {
            Some(Reply::Text(typed))
        } else if !chosen.is_empty() {
            Some(Reply::Options(chosen))
        } else {
            None
        };
        let key = item.key.clone();
        let send = button("send-answer", "Send answer")
            .primary()
            .disabled(busy || reply.is_none())
            .on_click(cx.listener(move |view, _, _, cx| {
                if let Some(reply) = reply.clone() {
                    view.submit(&key, Decision::Answer(reply), cx);
                }
            }));
        let key = item.key.clone();
        let skip = small_button("leave", "Let agent decide")
            .ghost()
            .disabled(busy)
            .on_click(cx.listener(move |view, _, _, cx| {
                view.submit(&key, Decision::Answer(Reply::Skipped), cx)
            }));
        panel
            .child(
                field(&input, 32.)
                    .bg(c.ground)
                    .aria_label("Write an answer"),
            )
            .child(h_flex().gap(u(8.)).justify_end().child(skip).child(send))
    }

    fn decision(&mut self, item: &Item, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let c = colors(cx);
        let busy = self.sending.contains(&item.key);
        let mut panel = v_flex().gap(u(13.)).py(u(16.));
        if let Some(error) = &item.session.error {
            return panel.child(div().text_color(c.red).child(error.clone()));
        }
        match &item.request {
            Some(Request::Approval { call, .. }) => {
                let key = item.key.clone();
                let approve = button("allow-once", "Allow once")
                    .primary()
                    .disabled(busy)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.submit(&key, Decision::Permit(Answer::approve()), cx)
                    }));
                let key = item.key.clone();
                let deny = button("deny-call", "Reject")
                    .disabled(busy)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.submit(&key, Decision::Permit(Answer::reject()), cx)
                    }));
                let args = serde_json::to_string_pretty(&call.arguments).unwrap_or_default();
                panel = panel
                    .child(headline(18., cx).child(format!("Allow {}?", call.name)))
                    .child(
                        div()
                            .id("approval")
                            .role(Role::Group)
                            .aria_label(format!("Allow {}? {args}", call.name))
                            .p(u(12.))
                            .rounded(u(7.))
                            .bg(c.code)
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(u(13.))
                            .line_height(u(20.))
                            .whitespace_normal()
                            .child(args),
                    )
                    .child(h_flex().justify_end().gap(u(8.)).child(deny).child(approve));
            }
            Some(Request::Question { ask, .. }) => {
                panel = panel.child(self.question(item, ask, window, cx))
            }
            None => panel = panel.child(caption("Loading request details…", cx)),
        }
        panel
    }

    fn detail(&mut self, item: &Item, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let info = &item.session.info;
        let c = colors(cx);
        let selected = item.clone();
        let open = small_button("view-chat", "Open conversation")
            .ghost()
            .on_click(cx.listener(move |view, _, _, cx| view.open(&selected, cx)));
        let mut controls = h_flex().flex_wrap().gap(u(6.)).child(open);
        let key = item.key.clone();
        if item.request.is_some() && matches!(self.page, Page::Needs | Page::Later) {
            let later = self.page == Page::Later;
            let label = if later { "Bring back" } else { "Snooze 15 min" };
            controls = controls.child(
                small_button("snooze", label)
                    .ghost()
                    .disabled(self.sending.contains(&key))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if !view.here() {
                            return;
                        }
                        if later {
                            view.memory.later.remove(&key);
                        } else {
                            view.memory
                                .later
                                .insert(key.clone(), Timestamp::now().0 + SNOOZE);
                        }
                        view.refresh(cx);
                    })),
            );
        }
        let id = info.id.clone();
        let pinned = self.memory.pinned.contains(&id);
        let pin = icon_button(
            "pin",
            icon(
                if pinned {
                    IconName::PinOff
                } else {
                    IconName::Pin
                },
                15.,
            ),
            if pinned {
                "Unpin session"
            } else {
                "Pin session"
            },
        )
        .on_click(cx.listener(move |view, _, _, cx| {
            if !view.memory.pinned.remove(&id) {
                view.memory.pinned.insert(id.clone());
            }
            view.refresh(cx);
        }));
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let path = ui_native_api::look::short_path(&info.cwd, home.as_deref());
        let location = format!("{}  ·  {path}", self.services.shell.machine());
        let mut detail = v_flex()
            .flex_none()
            .gap(u(5.))
            .pt(u(10.))
            .child(
                h_flex()
                    .gap(u(5.))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .text_size(u(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(item.title()),
                    )
                    .child(pin),
            )
            .child(
                caption(location.clone(), cx)
                    .id("location")
                    .role(Role::Note)
                    .aria_label(location),
            );
        if let Some(parent) = &info.parent {
            let title = self
                .snapshot
                .sessions
                .iter()
                .find(|s| s.info.id == parent.session)
                .map(|s| s.info.title.as_str())
                .unwrap_or(&parent.session.0);
            let relation = format!("{}  ·  Subtask of {title}", info.agent.0);
            detail = detail.child(
                caption(relation.clone(), cx)
                    .id("parent")
                    .role(Role::Note)
                    .aria_label(relation),
            );
        }
        if self.page == Page::Needs {
            detail = detail.child(self.decision(item, window, cx));
        } else {
            let mut facts = vec![item.session.activity.clone()];
            if let Some((done, total)) = item.session.progress {
                facts.push(format!("{done} of {total} steps"));
            }
            if let Some(start) = item.session.started
                && info.state != SessionState::Idle
            {
                facts.push(format!("Started {}", age(start)));
            }
            if let Some(until) = self.memory.later.get(&item.key) {
                let left = until.saturating_sub(Timestamp::now().0).div_ceil(60_000);
                facts.push(format!("Returns in {left} min"));
            }
            detail = detail.child(
                div()
                    .id("activity")
                    .role(Role::Status)
                    .aria_label(facts.join(" · "))
                    .pt(u(11.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(facts.join("  ·  ")),
            );
            let summary = match &item.request {
                Some(Request::Question { ask, .. }) => ask.text.clone(),
                Some(Request::Approval { call, .. }) => format!("Allow {}?", call.name),
                None => item.session.summary.clone(),
            };
            if !summary.is_empty() {
                detail = detail.child(
                    div()
                        .id("summary")
                        .role(Role::Note)
                        .aria_label(summary.clone())
                        .text_color(c.soft)
                        .child(summary),
                );
            }
            if let Some(warning) = item
                .session
                .warning
                .as_ref()
                .or(item.session.error.as_ref())
            {
                detail = detail.child(div().text_color(c.amber_text).child(warning.clone()));
            }
            if self.page == Page::Missions && item.pending() {
                let session = info.id.clone();
                controls = controls.child(small_button("decide", "Show requests").on_click(
                    cx.listener(move |view, _, _, cx| {
                        for page in [Page::Needs, Page::Later] {
                            if let Some(row) = view
                                .queue
                                .rows(page)
                                .iter()
                                .find(|r| r.session.info.id == session)
                            {
                                view.page = page;
                                view.selected = Some(row.key.clone());
                                view.take_focus = true;
                                view.refresh(cx);
                                break;
                            }
                        }
                    }),
                ));
            }
            if info.state == SessionState::Idle {
                let session = item.session.clone();
                let done = self.page == Page::Missions;
                let label = if done { "Mark done" } else { "Mark read" };
                controls = controls.child(small_button("mark", label).on_click(cx.listener(
                    move |view, _, _, cx| {
                        view.memory.see(&session);
                        if done {
                            view.memory
                                .done
                                .insert(session.info.id.clone(), session.info.last_seq);
                        }
                        view.refresh(cx);
                    },
                )));
            }
        }
        detail.child(controls)
    }

    fn list_item(&self, at: usize, item: &Item, cx: &mut Context<Self>) -> Button {
        let c = colors(cx);
        let key = item.key.clone();
        let selected = self.selected.as_ref() == Some(&key);
        let info = &item.session.info;
        let (symbol, color) = if item.pending() {
            (IconName::CircleAlert, c.amber_text)
        } else if item.session.warning.is_some()
            || info.outcome == Some(contract_agent::Outcome::Failed)
        {
            (IconName::CircleAlert, c.red)
        } else if self.memory.pinned.contains(&info.id) {
            (IconName::Pin, c.accent)
        } else if info.state == SessionState::Running {
            (IconName::CircleDashed, c.accent)
        } else {
            (IconName::Check, c.muted)
        };
        let desc = match &item.request {
            Some(Request::Question { ask, .. }) => ask.text.clone(),
            Some(Request::Approval { call, .. }) => format!("Allow {}?", call.name),
            None => item
                .session
                .warning
                .clone()
                .unwrap_or_else(|| item.session.activity.clone()),
        };
        let content = h_flex()
            .w_full()
            .gap(u(10.))
            .child(div().text_color(color).child(icon(symbol, 16.)))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .w_full()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(item.title()),
                    )
                    .child(caption(desc, cx).w_full().truncate()),
            )
            .child(caption(age(item.session.last_activity), cx));
        row(
            ("inbox-row", at),
            format!("Inspect {}", item.title()),
            selected,
            content,
        )
        .h(u(51.))
        .text_left()
        .on_click(cx.listener(move |view, _, _, cx| {
            view.selected = Some(key.clone());
            view.take_focus = true;
            cx.notify();
        }))
    }

    fn empty(&self, cx: &mut Context<Self>) -> Div {
        let c = colors(cx);
        let (title, help) = match self.page {
            Page::Needs => (
                "All caught up",
                "New questions and approval requests will appear here.",
            ),
            Page::Later => (
                "Nothing snoozed",
                "Requests you put aside return after 15 minutes.",
            ),
            Page::Missions => (
                "No open work",
                "Start a conversation to follow its progress here.",
            ),
            Page::CatchUp => (
                "You’re up to date",
                "Finished turns you missed will appear here.",
            ),
        };
        let mut content = v_flex()
            .items_center()
            .gap(u(10.))
            .pt(u(72.))
            .pb(u(38.))
            .text_center()
            .child(div().text_color(c.faint).child(icon(self.page.icon(), 38.)))
            .child(
                headline(20., cx)
                    .id("empty")
                    .role(Role::Status)
                    .aria_label(title)
                    .child(title),
            )
            .child(div().text_color(c.second).child(help));
        if self.page == Page::Needs && self.queue.running > 0 {
            let label = format!("View running sessions ({})", self.queue.running);
            content = content.child(
                button("running", label)
                    .on_click(cx.listener(|view, _, _, cx| view.choose(Page::Missions, cx))),
            );
        }
        if self.page == Page::Needs && !self.queue.rows(Page::CatchUp).is_empty() {
            content = content.child(
                button(
                    "catch-up",
                    format!("Catch up on {}", self.queue.rows(Page::CatchUp).len()),
                )
                .on_click(cx.listener(|view, _, _, cx| view.choose(Page::CatchUp, cx))),
            );
        } else {
            content = content.child(
                button("new", "New conversation")
                    .on_click(cx.listener(|view, _, _, _| view.services.shell.show_session(None))),
            );
        }
        content
    }
}

impl Render for Inbox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        let c = colors(cx);
        if std::mem::take(&mut self.take_focus) {
            window.focus(&self.focus, cx);
        }
        let mut tabs = segments(cx);
        for (at, page) in Page::ALL.into_iter().enumerate() {
            tabs = tabs.child(
                segment(
                    ("page", at),
                    format!("Show {}", page.label()),
                    self.page == page,
                    cx,
                )
                .tooltip(page.label())
                .child(icon(page.icon(), 15.))
                .on_click(cx.listener(move |view, _, _, cx| view.choose(page, cx))),
            );
        }
        let rows = self.queue.rows(self.page);
        let count = rows.len();
        let at = rows
            .iter()
            .position(|item| Some(&item.key) == self.selected.as_ref());
        let item = at.map(|i| rows[i].clone());
        let mut body = v_flex()
            .w_full()
            .max_w(u(800.))
            .mx_auto()
            .p(u(24.))
            .gap(u(12.))
            .child(
                h_flex()
                    .gap(u(8.))
                    .child(
                        headline(22., cx)
                            .id("page-heading")
                            .role(Role::Group)
                            .aria_label(self.page.label())
                            .min_w_0()
                            .flex_1()
                            .child(self.page.label()),
                    )
                    .children((!ui_native_api::look::sidebar_visible(cx)).then_some(tabs)),
            );
        if self.page == Page::Missions && self.queue.older > 0 {
            let label = if self.memory.include_older {
                "Hide completed work older than 7 days".to_string()
            } else {
                format!("Show {} older completed sessions", self.queue.older)
            };
            body = body.child(
                h_flex().child(small_button("older", label).ghost().on_click(cx.listener(
                    |view, _, _, cx| {
                        view.memory.include_older = !view.memory.include_older;
                        view.refresh(cx);
                    },
                ))),
            );
        }
        if let Some(error) = &self.snapshot.error {
            body = body.child(div().text_color(c.red).child(error.clone()));
        } else if !self.snapshot.ready || !self.here() {
            body = body.child(caption("Loading conversations…", cx));
        } else if let Some(item) = item {
            let mut bar = h_flex()
                .gap(u(6.))
                .pt(u(8.))
                .border_t_1()
                .border_color(c.line)
                .child(caption(
                    format!("{} of {count}", at.unwrap_or_default() + 1),
                    cx,
                ));
            if count > 1 {
                for (delta, name, label) in [
                    (-1, IconName::ChevronLeft, "Previous (K)"),
                    (1, IconName::ChevronRight, "Next (J)"),
                ] {
                    bar = bar.child(
                        icon_button(label, icon(name, 14.), label)
                            .on_click(cx.listener(move |view, _, _, cx| view.step(delta, cx))),
                    );
                }
                bar = bar.child(caption("J / K", cx));
            }
            if self.page == Page::CatchUp {
                bar = bar.child(div().flex_1()).child(
                    small_button("clear", "Mark all read")
                        .ghost()
                        .on_click(cx.listener(|view, _, _, cx| {
                            for item in view.queue.rows(Page::CatchUp) {
                                view.memory.see(&item.session);
                            }
                            view.refresh(cx);
                        })),
                );
            }
            body = body.child(bar).child(self.detail(&item, window, cx));
            if count > 1 {
                let mut list = v_flex()
                    .gap(u(2.))
                    .pt(u(12.))
                    .border_t_1()
                    .border_color(c.line);
                // Bound the number of controls even with a long session history.
                let start = at.unwrap_or_default() / 30 * 30;
                for (at, item) in self
                    .queue
                    .rows(self.page)
                    .iter()
                    .enumerate()
                    .skip(start)
                    .take(30)
                {
                    list = list.child(self.list_item(at, item, cx));
                }
                if count > 30 {
                    let mut pages = h_flex().gap(u(8.));
                    for (label, target) in [
                        ("Previous page", start.checked_sub(30)),
                        ("Next page", Some(start + 30)),
                    ] {
                        let Some(row) =
                            target.and_then(|index| self.queue.rows(self.page).get(index))
                        else {
                            continue;
                        };
                        let key = row.key.clone();
                        pages = pages.child(small_button(label, label).on_click(cx.listener(
                            move |view, _, _, cx| {
                                view.selected = Some(key.clone());
                                view.take_focus = true;
                                cx.notify();
                            },
                        )));
                    }
                    list = list.child(pages);
                }
                body = body.child(list);
            }
        } else {
            body = body.child(self.empty(cx));
        }
        let keys = cx.listener(|view, event: &KeyDownEvent, window, cx| {
            if !view.active
                || !view.focus.is_focused(window)
                || event.keystroke.modifiers.modified()
            {
                return;
            }
            match event.keystroke.key.as_str() {
                "j" | "down" => view.step(1, cx),
                "k" | "up" => view.step(-1, cx),
                _ => return,
            }
            cx.stop_propagation();
        });
        // A new decision starts at the top, even if the last one had long
        // arguments or the user selected it far down the list.
        let selected = self.selected.as_deref().unwrap_or_default();
        div()
            .id(SharedString::from(format!(
                "inbox-{}-{selected}",
                self.page.label()
            )))
            .track_focus(&self.focus)
            .on_key_down(keys)
            .size_full()
            .bg(c.ground)
            .text_color(c.text)
            .text_size(u(14.))
            .overflow_y_scroll()
            .child(body)
    }
}
