//! The branch of the session on the screen, in the title bar.

use std::sync::Arc;

use contract_agent::{AgentError, SessionId, SessionListItem, SessionState};
use contract_ui::UiShell;
use contract_workspace::{RepoStatus, WorkspaceService};
use gpui::{Context, IntoElement, Render, Task, Window, div};
use gpui_component::Sizable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use tokio::sync::mpsc;
use ui_native_api::{Followed, on_runtime};

use crate::VIEW;

type Items = mpsc::Receiver<Followed<SessionListItem, AgentError>>;

pub struct Branch {
    plugin: mh_core::Context,
    files: Arc<dyn WorkspaceService>,
    shell: Arc<dyn UiShell>,
    session: Option<SessionId>,
    status: Option<RepoStatus>,
    _tasks: [Task<()>; 2],
    _load: Task<()>,
}

impl Branch {
    pub fn new(
        plugin: mh_core::Context,
        files: Arc<dyn WorkspaceService>,
        shell: Arc<dyn UiShell>,
        mut items: Items,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut session = shell.session();
        let follow = cx.spawn(async move |this, cx| {
            loop {
                let id = session.borrow_and_update().clone();
                let shown = this.update(cx, |this: &mut Self, cx| {
                    (this.session, this.status) = (id, None);
                    this.load(cx);
                });
                if shown.is_err() || session.changed().await.is_err() {
                    return;
                }
            }
        });
        // A turn can go to another branch. Its end is the moment to look again.
        let ends = cx.spawn(async move |this, cx| {
            while let Some(item) = items.recv().await {
                let Followed::Item(SessionListItem::Session(info)) = item else {
                    continue;
                };
                let seen = this.update(cx, |this: &mut Self, cx| {
                    if this.session.as_ref() == Some(&info.id) && info.state == SessionState::Idle {
                        this.load(cx);
                    }
                });
                if seen.is_err() {
                    return;
                }
            }
        });
        Self {
            plugin,
            files,
            shell,
            session: None,
            status: None,
            _tasks: [follow, ends],
            _load: Task::ready(()),
        }
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            cx.notify();
            return;
        };
        let files = self.files.clone();
        let asked = session.clone();
        let status = on_runtime(&self.plugin, async move { files.status(asked).await });
        self._load = cx.spawn(async move |this, cx| {
            // An error means the same as no repository here: there is nothing to show.
            let status = status.await.ok().and_then(Result::ok).flatten();
            let _ = this.update(cx, |this: &mut Self, cx| {
                if this.session.as_ref() == Some(&session) {
                    this.status = status;
                    cx.notify();
                }
            });
        });
    }
}

impl Render for Branch {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let Some(status) = &self.status else {
            return div().into_any_element();
        };
        let branch = status.branch.as_deref().unwrap_or("no branch");
        let (text, name) = match status.is_mh_worktree {
            true => (
                format!("{branch} (worktree)"),
                format!("Branch {branch}, in a worktree of mh"),
            ),
            false => (branch.to_string(), format!("Branch {branch}")),
        };
        let to = self.shell.clone();
        Button::new("branch")
            .label(text)
            .ghost()
            .xsmall()
            .accessibility_label(name)
            .on_click(move |_, _, _| to.reveal(VIEW))
            .into_any_element()
    }
}
