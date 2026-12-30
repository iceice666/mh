//! The session log in SQLite.
//!
//! One thread owns the connection that writes. Reads use a second connection. The
//! reasons are in `plans/milestones.md`, "SQLite 的事件 log 和檔案鎖的結果".

mod db;
mod lock;
mod store;

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context as _;
use contract_session::SessionStore;
use mh_core::{Context, Manifest, Plugin, async_trait};

use crate::store::Store;

pub struct SessionSqlite {
    dir: PathBuf,
}

impl SessionSqlite {
    /// `dir` is the data directory of mh.
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }
}

#[async_trait]
impl Plugin for SessionSqlite {
    fn manifest(&self) -> Manifest {
        Manifest::new("session-sqlite").provides::<dyn SessionStore>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        db::create_dir(&self.dir)
            .with_context(|| format!("cannot make the directory {}", self.dir.display()))?;
        let lock = lock::acquire(&self.dir.join("sessions.lock")).await?;
        let path = self.dir.join("sessions.db");
        let shown = path.display().to_string();
        let opened = tokio::task::spawn_blocking(move || db::open(&path)).await?;
        let (writer, reader) = opened.with_context(|| format!("cannot open {shown}"))?;
        let (store, stop) = Store::start(writer, reader, lock)?;
        ctx.effect(stop)?;
        ctx.provide::<dyn SessionStore>(Arc::new(store))?;
        Ok(())
    }
}
