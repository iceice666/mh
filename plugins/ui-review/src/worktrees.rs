//! The settings page with the worktrees that mh made. Nothing removes them by itself:
//! the user does it here.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use contract_agent::AgentService;
use contract_workspace::{WorkspaceError, WorkspaceService, Worktree};
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, Role,
    StatefulInteractiveElement as _, Styled as _, Task, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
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
        cx: &mut Context<Self>,
    ) -> Self {
        let mut page = Self {
            plugin,
            agent,
            files,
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
        let muted = cx.theme().muted_foreground;
        let path = row.tree.path.clone();
        let name = path.display().to_string();
        let usage = match row.is_used {
            true => "a session works in it",
            false => "no session works in it",
        };
        let about = format!(
            "Branch {} from {} of {}, {usage}",
            row.tree.branch,
            row.tree.base,
            row.tree.repo.display()
        );
        let line = h_flex()
            .id(("tree", at))
            .role(Role::Group)
            .aria_label(format!("Worktree {name}, {usage}"))
            .w_full()
            .gap_3()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().child(name.clone()))
                    .child(div().truncate().text_sm().text_color(muted).child(about)),
            );
        if let Some((_, force)) = self.removing.as_ref().filter(|(asked, _)| *asked == path) {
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
            let yes = Button::new(("gone", at)).label(label).danger().small();
            let yes = yes.accessibility_label(format!("{label}: {name}"));
            let no = Button::new(("keep", at)).label("Keep").ghost().small();
            return line
                .child(yes.on_click(remove))
                .child(no.on_click(keep))
                .into_any_element();
        }
        let ask = cx.listener(move |this: &mut Self, _, _, cx| {
            this.removing = Some((path.clone(), false));
            cx.notify();
        });
        let remove = Button::new(("remove", at)).label("Remove").ghost().small();
        let remove = remove.accessibility_label(format!("Remove the worktree {name}"));
        line.child(remove.on_click(ask)).into_any_element()
    }
}

impl Render for Worktrees {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.asked_at.elapsed() > FRESH {
            self.load(cx);
        }
        let muted = cx.theme().muted_foreground;
        // A screen reader gets these lines too.
        let about = |text: String| {
            let line = div()
                .id(gpui::SharedString::from(text.clone()))
                .role(Role::Status)
                .aria_label(text.clone());
            line.text_sm().text_color(muted).child(text)
        };
        let rows: Vec<AnyElement> = match &self.rows {
            None => vec![about("Loading the worktrees".to_string()).into_any_element()],
            Some(Err(error)) => vec![about(error.clone()).into_any_element()],
            Some(Ok(rows)) if rows.is_empty() => {
                vec![about("mh made no worktree.".to_string()).into_any_element()]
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
            line.text_color(cx.theme().danger).child(error)
        });
        v_flex()
            .id("worktrees")
            .role(Role::Group)
            .aria_label("Worktrees")
            .w_full()
            .max_w(px(720.))
            .gap_3()
            .p_6()
            .child(div().text_xl().child("Worktrees"))
            .child(about(
                "A new session can work in its own worktree, with a new branch. The worktree \
                 stays when the session is archived or deleted. Removing it here keeps its \
                 branch."
                    .to_string(),
            ))
            .children(error)
            .children(rows)
    }
}
