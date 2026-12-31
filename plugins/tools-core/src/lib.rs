//! The tool registry, the steps of a tool call, and the tool `read_output`.

mod outputs;
mod registry;

use std::path::PathBuf;
use std::sync::Arc;

use contract_tools::{SessionDeleted, ToolRegistry};
use mh_core::{Context, Manifest, Plugin, async_trait};

use crate::outputs::Outputs;
use crate::registry::Registry;

const NAME: &str = "tools-core";

pub struct ToolsCore {
    outputs: PathBuf,
}

impl ToolsCore {
    /// `data_dir` is the data directory of mh. Outputs that are too long for the log
    /// are stored in it.
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            outputs: data_dir.join("outputs"),
        }
    }
}

#[async_trait]
impl Plugin for ToolsCore {
    fn manifest(&self) -> Manifest {
        Manifest::new(NAME).provides::<dyn ToolRegistry>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let outputs = Outputs::new(self.outputs.clone());
        let registry = Arc::new(Registry::new(ctx.clone(), outputs.clone()));
        registry.register(&ctx, outputs.read_tool(&ctx))?;
        let for_delete = outputs.clone();
        ctx.on::<SessionDeleted>(move |event: Arc<SessionDeleted>| {
            let outputs = for_delete.clone();
            async move {
                outputs.forget(&event.session).await;
                Ok(())
            }
        })?;
        ctx.provide::<dyn ToolRegistry>(registry)?;
        Ok(())
    }
}
