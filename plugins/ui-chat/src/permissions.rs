//! The settings page for what the agent may do without a question.

use std::sync::Arc;
use std::time::{Duration, Instant};

use contract_agent::{AgentService, Mode, RuleId, StoredRule};
use contract_ui::UiShell;
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, Role,
    StatefulInteractiveElement as _, Styled as _, Task, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{ActiveTheme as _, Selectable as _, Sizable as _, h_flex, v_flex};
use ui_native_api::on_runtime;

use crate::choice::Choices;

/// How old the rules on the page can be when it is drawn. The page is not told when
/// the user opens it, and the answers in a conversation add rules in the meantime.
const FRESH: Duration = Duration::from_secs(2);

pub struct Permissions {
    plugin: mh_core::Context,
    agent: Arc<dyn AgentService>,
    shell: Arc<dyn UiShell>,
    choices: Choices,
    mode: Mode,
    /// `None` until the agent has answered.
    rules: Option<Vec<StoredRule>>,
    asked_at: Instant,
    error: Option<String>,
    _load: Task<()>,
    _watch: Task<()>,
}

impl Permissions {
    pub fn new(
        plugin: mh_core::Context,
        agent: Arc<dyn AgentService>,
        shell: Arc<dyn UiShell>,
        choices: Choices,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut chosen = choices.watch();
        let watch = cx.spawn(async move |page, cx| {
            loop {
                let mode = chosen.borrow_and_update().mode;
                let set = page.update(cx, |page: &mut Self, cx| {
                    page.mode = mode;
                    cx.notify();
                });
                if set.is_err() || chosen.changed().await.is_err() {
                    return;
                }
            }
        });
        let mut page = Self {
            plugin,
            agent,
            shell,
            mode: choices.get().mode,
            choices,
            rules: None,
            asked_at: Instant::now(),
            error: None,
            _load: Task::ready(()),
            _watch: watch,
        };
        page.load(cx);
        page
    }

    /// Asks the agent for the rules. The answers of the conversation add to them, so
    /// the page asks again each time it is shown.
    fn load(&mut self, cx: &mut Context<Self>) {
        self.asked_at = Instant::now();
        let agent = self.agent.clone();
        let rules = on_runtime(&self.plugin, async move { agent.list_rules(None).await });
        self._load = cx.spawn(async move |page, cx| {
            let Ok(rules) = rules.await else {
                return;
            };
            let _ = page.update(cx, |page: &mut Self, cx| {
                match rules {
                    Ok(rules) => (page.rules, page.error) = (Some(rules), None),
                    Err(error) => page.error = Some(error.to_string()),
                }
                cx.notify();
            });
        });
    }

    fn remove(&mut self, rule: RuleId, cx: &mut Context<Self>) {
        let (agent, shell) = (self.agent.clone(), self.shell.clone());
        let removed = on_runtime(&self.plugin, async move {
            let removed = agent.remove_rule(rule).await;
            if let Err(error) = &removed {
                shell.notify(format!("The rule was not removed: {error}"));
            }
        });
        self._load = cx.spawn(async move |page, cx| {
            let _ = removed.await;
            let _ = page.update(cx, |page: &mut Self, cx| page.load(cx));
        });
    }

    fn rule(&self, at: usize, stored: &StoredRule, cx: &mut Context<Self>) -> AnyElement {
        let what = match &stored.rule.prefix {
            Some(prefix) => format!("{} commands that begin with `{prefix}`", stored.rule.tool),
            None => format!("Every call of {}", stored.rule.tool),
        };
        let dir = stored.dir.to_string_lossy().into_owned();
        let id = stored.id.clone();
        let remove = cx.listener(move |page: &mut Self, _, _, cx| page.remove(id.clone(), cx));
        let button = Button::new(("remove", at))
            .label("Remove")
            .outline()
            .xsmall();
        let button = button.accessibility_label(format!("Remove the rule: {what} in {dir}"));
        h_flex()
            .id(("rule", at))
            .role(Role::Group)
            .aria_label(format!("Rule: {what} in {dir}"))
            .w_full()
            .gap_4()
            .justify_between()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().child(what))
                    .child(
                        div()
                            .truncate()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(dir),
                    ),
            )
            .child(button.on_click(remove))
            .into_any_element()
    }
}

impl Render for Permissions {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.asked_at.elapsed() > FRESH {
            self.load(cx);
        }
        let muted = cx.theme().muted_foreground;
        let modes = [
            (
                Mode::Ask,
                "Ask",
                "Every call that changes something waits for an answer.",
            ),
            (
                Mode::AcceptEdits,
                "Accept edits",
                "Changes of files in the working directory run. Everything else is asked about.",
            ),
            (Mode::Full, "Full access", "Nothing is asked about."),
        ];
        let about = modes.iter().find(|(mode, ..)| *mode == self.mode);
        let about = about.map(|(_, _, about)| *about).unwrap_or_default();
        let buttons = modes.iter().enumerate().map(|(at, (mode, label, _))| {
            let mode = *mode;
            let choose = cx.listener(move |page: &mut Self, _, _, _| {
                page.choices.change(|choice| choice.mode = mode);
            });
            let button = Button::new(("mode", at)).label(*label).outline().small();
            button.selected(mode == self.mode).on_click(choose)
        });
        let buttons: Vec<_> = buttons.collect();
        let rules = self.rules.clone().unwrap_or_default();
        let rows: Vec<AnyElement> = rules
            .iter()
            .enumerate()
            .map(|(at, rule)| self.rule(at, rule, cx))
            .collect();
        let nothing = (self.rules.is_some() && rows.is_empty()).then(|| {
            let text = "No rule is kept for a directory.";
            let line = div().id("nothing").role(Role::Status).aria_label(text);
            line.text_color(muted).child(text)
        });
        let error = self.error.clone().map(|error| {
            let line = div()
                .id("error")
                .role(Role::Alert)
                .aria_label(error.clone());
            line.text_color(cx.theme().danger).child(error)
        });
        let again = cx.listener(|page: &mut Self, _, _, cx| page.load(cx));
        v_flex()
            .id("permissions")
            .role(Role::Group)
            .aria_label("Permissions")
            .w_full()
            .max_w(px(720.))
            .gap_4()
            .p_6()
            .child(div().text_xl().child("Permissions"))
            .child(
                v_flex()
                    .gap_1()
                    .child("New sessions start with")
                    .child(h_flex().gap_1().children(buttons))
                    .child(div().text_sm().text_color(muted).child(about)),
            )
            .child(
                h_flex()
                    .justify_between()
                    .child("Rules for a directory")
                    .child(
                        Button::new("reload")
                            .label("Read again")
                            .ghost()
                            .xsmall()
                            .accessibility_label("Read the rules again")
                            .on_click(again),
                    ),
            )
            .child(div().text_sm().text_color(muted).child(
                "An answer with \u{201c}always\u{201d} for a directory keeps a rule here. The \
                 rules of one session are in that session, and end with it.",
            ))
            .children(error)
            .children(nothing)
            .children(rows)
    }
}
