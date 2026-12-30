//! Tools for the files in the working directory of a session.

mod confine;
mod tools;

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context as _;
use contract_tools::ToolRegistry;
use mh_core::{Context, Manifest, Plugin, async_trait};

use crate::confine::Confine;

pub struct ToolFs {
    denied: Vec<PathBuf>,
}

impl ToolFs {
    /// `denied` are the directories of mh itself. They hold credentials, so no tool
    /// here opens anything in them, also when they are in the working directory.
    pub fn new(denied: Vec<PathBuf>) -> Self {
        Self { denied }
    }
}

#[async_trait]
impl Plugin for ToolFs {
    fn manifest(&self) -> Manifest {
        Manifest::new("tool-fs").requires::<dyn ToolRegistry>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let registry = ctx.require::<dyn ToolRegistry>()?;
        let confine = Confine::new(&self.denied).context("cannot prepare the directories of mh")?;
        for tool in tools::all(&ctx, &Arc::new(confine)) {
            registry.register(&ctx, tool)?;
        }
        Ok(())
    }
}
