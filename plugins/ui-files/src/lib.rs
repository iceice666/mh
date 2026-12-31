//! The files of the working directory of a session: a tree, and the content of one
//! file. Nothing can be changed here.

mod tree;
mod view;

use contract_ui::{Slot, UiShell};
use contract_workspace::WorkspaceService;
use mh_core::{Manifest, Plugin, async_trait};
use ui_native_api::{ViewFactory, ViewHost, ViewInfo};

use crate::view::Files;

/// The name of the view, for `reveal`.
pub const VIEW: &str = "files";

pub struct UiFiles;

#[async_trait]
impl Plugin for UiFiles {
    fn manifest(&self) -> Manifest {
        Manifest::new("ui-files")
            .requires::<dyn WorkspaceService>()
            .requires::<dyn UiShell>()
            .requires::<dyn ViewHost>()
    }

    async fn apply(&self, ctx: mh_core::Context) -> anyhow::Result<()> {
        let workspace = ctx.require::<dyn WorkspaceService>()?;
        let shell = ctx.require::<dyn UiShell>()?;
        let views = ctx.require::<dyn ViewHost>()?;
        let plugin = ctx.clone();
        let view =
            ViewFactory::new(move |window, cx| Files::new(plugin, workspace, shell, window, cx));
        let info = ViewInfo::new(VIEW, "Files");
        views.add_view(&ctx, Slot::SidebarRight, info, view)?;
        Ok(())
    }
}
