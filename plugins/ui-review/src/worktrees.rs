//! The settings page with the worktrees that mh made. Nothing removes them by itself:
//! the user does it here.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use contract_agent::AgentService;
use contract_ui::UiShell;
use contract_workspace::{WorkspaceError, WorkspaceService, Worktree};
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, Role,
    StatefulInteractiveElement as _, Styled as _, Task, Window, div,
};
use gpui_component::button::ButtonVariants as _;
use gpui_component::h_flex;
use ui_native_api::look::{button, colors, settings, u};
use ui_native_api::on_runtime;

/// How old the page can be when it is drawn. It is not told when the user opens it.
const FRESH: Duration = Duration::from_secs(2);
const PAGE: u32 = 200;

/// A worktree, and whether a session works in it.
struct Row {
    tree: Worktree,
    is_used: bool,
}

pub struct Worktrees {
    plugin: mh_core::Context,
    agent: Arc<dyn AgentService>,
    files: Arc<dyn WorkspaceService>,
    shell: Arc<dyn UiShell>,
    rows: Option<Result<Vec<Row>, String>>,
    error: Option<String>,
    /// The worktree that the user is asked about once more, and whether it has changes
    /// that would be lost.
    removing: Option<(PathBuf, bool)>,
    asked_at: Instant,
    _load: Task<()>,
}

impl Worktrees {
    pub fn new(
        plugin: mh_core::Context,
        agent: Arc<dyn AgentService>,
        files: Arc<dyn WorkspaceService>,
        shell: Arc<dyn UiShell>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut page = Self {
            plugin,
            agent,
            files,
            shell,
            rows: None,
            error: None,
            removing: None,
            asked_at: Instant::now(),
            _load: Task::ready(()),
        };
        page.load(cx);
        page
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.asked_at = Instant::now();
        let (agent, files) = (self.agent.clone(), self.files.clone());
        let answer = on_runtime(&self.plugin, async move {
            let trees = files.list_worktrees().await.map_err(|e| e.to_string())?;
            // All sessions, also the archived ones: they can go on later.
            let mut used = Vec::new();
            let mut after = None;
            loop {
                let page = agent.list_sessions(after, PAGE).await;
                let page = page.map_err(|e| e.to_string())?;
                used.extend(page.sessions.into_iter().map(|session| session.cwd));
                after = page.next;
                if after.is_none() {
                    break;
                }
            }
            let row = |tree: Worktree| Row {
                is_used: used.contains(&tree.path),
                tree,
            };
            Ok(trees.into_iter().map(row).collect())
        });
        self._load = cx.spawn(async move |this, cx| {
            if let Ok(rows) = answer.await {
                let _ = this.update(cx, |this: &mut Self, cx| {
                    this.rows = Some(rows);
                    cx.notify();
                });
            }
        });
    }

    fn remove(&mut self, path: PathBuf, force: bool, cx: &mut Context<Self>) {
        self.removing = None;
        let files = self.files.clone();
        let of = path.clone();
        let removed = on_runtime(&self.plugin, async move {
            files.remove_worktree(of, force).await
        });
        cx.spawn(async move |this, cx| {
            let Ok(removed) = removed.await else {
                return;
            };
            let _ = this.update(cx, |this: &mut Self, cx| {
                match removed {
                    Ok(()) => this.error = None,
                    // It has changes that are not committed. The user decides again.
                    Err(WorkspaceError::Conflict(why)) if !force => {
                        this.error = Some(why);
                        this.removing = Some((path, true));
                    }
                    Err(error) => this.error = Some(error.to_string()),
                }
                this.load(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn row(&self, at: usize, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let path = row.tree.path.clone();
        let name = path.display().to_string();
        let usage = match row.is_used {
            true => "a session works in it",
            false => "no session works in it",
        };
        let about = format!(
            "From {} of {} \u{b7} {usage}",
            row.tree.base,
            row.tree.repo.display()
        );
        let asked = self.removing.as_ref().filter(|(asked, _)| *asked == path);
        let buttons = h_flex().gap(u(8.));
        let buttons = match asked {
            Some((_, force)) => {
                let (force, gone) = (*force, path.clone());
                let remove = cx.listener(move |this: &mut Self, _, _, cx| {
                    this.remove(gone.clone(), force, cx);
                });
                let keep = cx.listener(|this: &mut Self, _, _, cx| {
                    this.removing = None;
                    cx.notify();
                });
                let label = match force {
                    true => "Remove with its changes",
                    false => "Remove",
                };
                let yes = button(("gone", at), label).danger();
                let yes = yes.accessibility_label(format!("{label}: {name}"));
                buttons
                    .child(yes.on_click(remove))
                    .child(button(("keep", at), "Keep").on_click(keep))
            }
            None => {
                let ask = cx.listener(move |this: &mut Self, _, _, cx| {
                    this.removing = Some((path.clone(), false));
                    cx.notify();
                });
                let remove = button(("remove", at), "Remove");
                let remove = remove.accessibility_label(format!("Remove the worktree {name}"));
                buttons.child(remove.on_click(ask))
            }
        };
        // The end of the path says more than its start.
        let place = div()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis_start()
            .child(name.clone());
        let title = div().truncate().child(row.tree.branch.clone());
        let about = gpui_component::v_flex()
            .child(place)
            .child(div().truncate().child(about));
        settings::row(title, about, buttons, cx)
            .id(("tree", at))
            .role(Role::Group)
            .aria_label(format!("Worktree {name}, {usage}"))
            .into_any_element()
    }
}

impl Render for Worktrees {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.asked_at.elapsed() > FRESH {
            self.load(cx);
        }
        let rows: Vec<AnyElement> = match &self.rows {
            None => vec![settings::empty_row("Loading the worktrees", cx)],
            Some(Err(error)) => vec![settings::empty_row(error.clone(), cx)],
            Some(Ok(rows)) if rows.is_empty() => {
                vec![settings::empty_row("mh made no worktree.", cx)]
            }
            Some(Ok(rows)) => {
                let rows = rows.iter().enumerate();
                rows.map(|(at, row)| self.row(at, row, cx)).collect()
            }
        };
        let error = self.error.clone().map(|error| {
            let line = div()
                .id("error")
                .role(Role::Alert)
                .aria_label(error.clone());
            line.text_color(colors(cx).red).child(error)
        });
        settings::page(
            "Worktrees",
            "A new session can work in its own worktree, with a new branch. The worktree stays \
             when the session is archived or deleted. Removing it here keeps its branch.",
            &self.shell.machine(),
            cx,
        )
        .children(error)
        .child(settings::rows(rows, cx))
    }
}
