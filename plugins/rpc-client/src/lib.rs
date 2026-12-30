//! The agent and the credentials of a server, as if they were in this process.
//!
//! The specification is `plans/remote.md`. The Services stay when the connection is
//! lost: calls fail at once, and subscriptions go on after the next connection.

mod connection;
mod follow;
mod link;
mod service;

use std::path::Path;
use std::sync::Arc;

use contract_agent::AgentService;
use contract_auth::AuthService;
use contract_remote::{LinkChanged, LinkWatch};
use contract_ui::UiFeed;
use mh_core::{Context, Manifest, Plugin, async_trait};
use mh_profile::{ConfigError, PluginConfig};
use rpc_protocol::TokenFile;
use serde::Deserialize;
use tokio::sync::{mpsc, watch};

use crate::link::{Address, Link};
use crate::service::Remote;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    /// `ws://host:port`
    url: String,
    token_file: Option<String>,
}

pub struct RpcClient(Address);

impl RpcClient {
    /// `dir` is the config directory of mh.
    pub fn new(config: &PluginConfig<'_>, dir: &Path) -> Result<Self, ConfigError> {
        let settings: Settings = config.parse()?;
        let token = TokenFile::new(settings.token_file.as_deref(), dir);
        let address = Address::new(&settings.url, token);
        address.map(Self).map_err(|e| config.error(e))
    }
}

#[async_trait]
impl Plugin for RpcClient {
    fn manifest(&self) -> Manifest {
        Manifest::new("rpc-client")
            .provides::<dyn AgentService>()
            .provides::<dyn AuthService>()
            .provides::<dyn UiFeed>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        // Without a token no connection can work. A server that is away can come back.
        self.0.token.read()?;
        let (changes, mut changed) = mpsc::unbounded_channel::<LinkChanged>();
        let link = Arc::new(Link::new());
        // Nobody can ask before the first try has a result.
        let last = watch::Sender::new(LinkChanged::Connected);
        let current = last.subscribe();
        ctx.on::<LinkWatch>(move |question: Arc<LinkWatch>| {
            let _ = question.answer.send(current.clone());
            async { Ok(()) }
        })?;
        let emitter = ctx.clone();
        // Not in the task of the connection: a handler can use the connection.
        ctx.spawn(async move {
            while let Some(change) = changed.recv().await {
                last.send_replace(change.clone());
                emitter.emit(change).await;
            }
        })?;
        let (work, stop) = (
            link.clone().run(self.0.clone(), changes),
            ctx.cancel_token(),
        );
        let ending = link.clone();
        ctx.spawn(async move {
            tokio::select! {
                () = work => {}
                () = stop.cancelled() => ending.stop("the plugin `rpc-client` stopped"),
            }
        })?;
        // So that the first calls do not fail only because they are early.
        link.tried().await;
        let remote = Arc::new(Remote(link));
        ctx.provide::<dyn AgentService>(remote.clone())?;
        ctx.provide::<dyn AuthService>(remote.clone())?;
        ctx.provide::<dyn UiFeed>(remote)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_settings_are_refused() {
        PluginConfig::assert_no_unknown_fields::<Settings>(
            "url = \"ws://127.0.0.1:1\"\ntoken_file = \"t\"",
        );
    }
}
