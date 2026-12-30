//! Keeps the credentials of Sign in with ChatGPT and refreshes them.
//!
//! The sign-in itself is in `crates/siwc`. Whoever runs it gives the result to
//! [`AuthService::import`].

mod service;
mod store;

use std::path::PathBuf;
use std::sync::Arc;

use contract_auth::{AuthService, Credentials};
use mh_core::{Context, Manifest, Plugin, async_trait};
use siwc::Siwc;

use crate::service::{Handle, Service};
use crate::store::Store;

pub struct AuthSiwc {
    dir: PathBuf,
    siwc: Siwc,
}

impl AuthSiwc {
    /// `dir` is the data directory of mh.
    pub fn new(dir: PathBuf, siwc: Siwc) -> Self {
        Self { dir, siwc }
    }
}

#[async_trait]
impl Plugin for AuthSiwc {
    fn manifest(&self) -> Manifest {
        Manifest::new("auth-siwc")
            .provides::<dyn AuthService>()
            .provides::<dyn Credentials>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        data_lock::create_dir(&self.dir)?;
        // Two processes that refresh the same token would end the session.
        let lock = self.dir.join("credentials.lock");
        let lock = data_lock::acquire(&lock, "the credentials").await?;
        ctx.effect(async move { drop(lock) })?;
        let store = Store::open(self.dir.join("credentials.json"))?;
        let service = Service::new(ctx.clone(), self.siwc.clone(), store);
        let handle = Arc::new(Handle(Arc::new(service)));
        ctx.provide::<dyn AuthService>(handle.clone())?;
        ctx.provide::<dyn Credentials>(handle)?;
        Ok(())
    }
}
