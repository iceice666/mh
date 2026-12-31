//! The choice of a new session to work in a worktree of its own, with a new branch.

use std::path::PathBuf;
use std::sync::Arc;

use contract_agent::AgentService;
use contract_workspace::{Branch, WorkspaceService};
use gpui::{
    AnyElement, Context, IntoElement, ParentElement as _, Render, Styled as _, Task, Window,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::{Selectable as _, Sizable as _, h_flex};
use ui_native_api::on_runtime;

pub struct Tree {
    plugin: mh_core::Context,
    agent: Arc<dyn AgentService>,
    files: Arc<dyn WorkspaceService>,
    /// The repository, and its branches. `None` when the directory is in none, or
    /// when the server does not say.
    repo: Option<(PathBuf, Vec<Branch>)>,
    is_on: bool,
    /// The branch that the new one starts from.
    base: Option<String>,
    /// The number of the newest question. Answers to older ones are dropped.
    round: u64,
    _load: Task<()>,
}

impl Tree {
    pub fn new(
        plugin: mh_core::Context,
        agent: Arc<dyn AgentService>,
        files: Arc<dyn WorkspaceService>,
    ) -> Self {
        Self {
            plugin,
            agent,
            files,
            repo: None,
            is_on: false,
            base: None,
            round: 0,
            _load: Task::ready(()),
        }
    }

    /// The user chose this directory for a new session. `None` is the default of the
    /// agent.
    pub fn look(&mut self, dir: Option<PathBuf>, cx: &mut Context<Self>) {
        self.round += 1;
        let round = self.round;
        (self.repo, self.is_on, self.base) = (None, false, None);
        let (agent, files) = (self.agent.clone(), self.files.clone());
        let answer = on_runtime(&self.plugin, async move {
            let dir = match dir {
                Some(dir) => dir,
                None => agent.list_directories(None).await.ok()?.path,
            };
            // An error is no repository, or a server that keeps its files.
            let branches = files.branches(dir.clone()).await.ok()?;
            Some((dir, branches))
        });
        self._load = cx.spawn(async move |this, cx| {
            let Ok(repo) = answer.await else {
                return;
            };
            let _ = this.update(cx, |this: &mut Self, cx| {
                if this.round == round {
                    let current = |all: &Vec<Branch>| {
                        let current = all.iter().find(|branch| branch.is_current);
                        current.or(all.first()).map(|branch| branch.name.clone())
                    };
                    this.base = repo.as_ref().and_then(|(_, all)| current(all));
                    this.repo = repo;
                    cx.notify();
                }
            });
        });
        cx.notify();
    }

    /// The repository and the branch for a new worktree, when the user wants one.
    pub fn value(&self) -> Option<(PathBuf, String)> {
        let (repo, _) = self.repo.as_ref().filter(|_| self.is_on)?;
        Some((repo.clone(), self.base.clone()?))
    }
}

impl Render for Tree {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Nothing to choose without a repository that has a branch.
        let (Some((_, branches)), Some(base)) = (&self.repo, &self.base) else {
            return h_flex().into_any_element();
        };
        let toggle = cx.listener(|this: &mut Self, _, _, cx| {
            this.is_on = !this.is_on;
            cx.notify();
        });
        let name = match self.is_on {
            true => "New worktree, on",
            false => "New worktree, off",
        };
        let switch = Button::new("worktree")
            .label("New worktree")
            .ghost()
            .small()
            .selected(self.is_on)
            .accessibility_label(name)
            .on_click(toggle);
        let from: Option<AnyElement> = self.is_on.then(|| {
            let (tree, all, now) = (cx.weak_entity(), branches.clone(), base.clone());
            let button = Button::new("base")
                .label(format!("from {base}"))
                .ghost()
                .small()
                .accessibility_label(format!("New branch from {base}"));
            let menu = button.dropdown_menu(move |mut menu, _, _| {
                for branch in &all {
                    let (tree, name) = (tree.clone(), branch.name.clone());
                    let item = PopupMenuItem::new(name.clone()).checked(name == now);
                    menu = menu.item(item.on_click(move |_, _, cx| {
                        let name = name.clone();
                        let _ = tree.update(cx, |tree, cx| {
                            tree.base = Some(name);
                            cx.notify();
                        });
                    }));
                }
                menu
            });
            menu.into_any_element()
        });
        h_flex()
            .gap_1()
            .child(switch)
            .children(from)
            .into_any_element()
    }
}
