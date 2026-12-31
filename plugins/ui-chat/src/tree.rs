//! The choice of a new session to work in a worktree of its own, with a new branch.

use std::path::PathBuf;
use std::sync::Arc;

use contract_agent::AgentService;
use contract_workspace::{Branch, WorkspaceService};
use gpui::{
    AnyElement, Context, IntoElement, ParentElement as _, Render, SharedString, Styled as _, Task,
    Window, div,
};
use gpui_component::h_flex;
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use ui_native_api::look::{IconName, icon, tick, u};
use ui_native_api::on_runtime;

use crate::directory::{chip, fact};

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

impl Tree {
    /// The branch. For a new worktree it is the one to start from, which the user can
    /// choose. Without one it only says where the session works.
    fn branch(&self, branches: &[Branch], base: &str, cx: &mut Context<Self>) -> AnyElement {
        let name = SharedString::from(base.to_string());
        if !self.is_on {
            return fact(IconName::GitBranch, name, cx).into_any_element();
        }
        let name = div().max_w(u(220.)).truncate().child(name);
        let (tree, all, now) = (cx.weak_entity(), branches.to_vec(), base.to_string());
        let (sign, arrow) = (icon(IconName::GitBranch, 13.), Some(IconName::ChevronDown));
        let button = chip("base", sign, name, arrow, cx)
            .accessibility_label(format!("New branch from {base}"));
        let menu = button.dropdown_menu(move |menu, _, _| {
            let mut menu = menu.scrollable(true).label("The new branch starts from");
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
    }
}

impl Render for Tree {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Nothing to choose without a repository that has a branch.
        let (Some((_, branches)), Some(base)) = (&self.repo, &self.base) else {
            return div().into_any_element();
        };
        let toggle = cx.listener(|this: &mut Self, _, _, cx| {
            this.is_on = !this.is_on;
            cx.notify();
        });
        let name = match self.is_on {
            true => "New worktree, on",
            false => "New worktree, off",
        };
        let switch = chip("worktree", tick(self.is_on, cx), "New worktree", None, cx)
            .accessibility_label(name)
            .on_click(toggle);
        let branch = self.branch(branches, base, cx);
        h_flex()
            .gap(u(6.))
            .child(branch)
            .child(switch)
            .into_any_element()
    }
}
