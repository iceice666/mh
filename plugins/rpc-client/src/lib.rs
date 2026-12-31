//! The agent and the credentials of a server, as if they were in this process.
//!
//! The specification is `plans/remote.md`. The Services stay when the connection is
//! lost: calls fail at once, and subscriptions go on after the next connection.

mod book;
mod connection;
mod follow;
mod link;
mod service;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use contract_agent::AgentService;
use contract_auth::AuthService;
use contract_remote::{
    Connection, ConnectionName, Connections, ConnectionsWatch, LinkChanged, LinkState, LinkWatch,
    ServicesWatch,
};
use contract_terminal::TerminalService;
use contract_tools::{JobsWatch, ShellJobs};
use contract_ui::UiFeed;
use contract_workspace::WorkspaceService;
use mh_core::{Context, Manifest, Plugin, async_trait};
use mh_profile::{ConfigError, PluginConfig};
use rpc_protocol::TokenFile;
use serde::Deserialize;
use tokio::sync::{mpsc, watch};

use crate::book::Book;
use crate::link::{Address, Link};
use crate::service::{Remote, Wire};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    /// `ws://host:port`
    url: String,
    token_file: Option<String>,
}

pub struct RpcClient {
    /// The config directory.
    dir: PathBuf,
    /// The server of the profile.
    first: Connection,
    address: Address,
}

impl RpcClient {
    /// `dir` is the config directory of mh.
    pub fn new(config: &PluginConfig<'_>, dir: &Path) -> Result<Self, ConfigError> {
        let settings: Settings = config.parse()?;
        let token = TokenFile::new(settings.token_file.as_deref(), dir);
        let address = Address::new(&settings.url, token).map_err(|e| config.error(e))?;
        let first = Connection {
            name: ConnectionName::default(),
            url: settings.url,
            token_file: settings
                .token_file
                .unwrap_or_else(|| "token".to_string())
                .into(),
        };
        Ok(Self {
            dir: dir.to_path_buf(),
            first,
            address,
        })
    }
}

#[async_trait]
impl Plugin for RpcClient {
    fn manifest(&self) -> Manifest {
        Manifest::new("rpc-client")
            .provides::<dyn AgentService>()
            .provides::<dyn AuthService>()
            .provides::<dyn UiFeed>()
            // Always, so that the panels do not wait. When the server does not export
            // one of them, its calls say so.
            .provides::<dyn WorkspaceService>()
            .provides::<dyn TerminalService>()
            // Optional like the two above: without an export the calls say so.
            .provides::<dyn ShellJobs>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        // Without a token no connection can work. A server that is away can come back.
        self.address.token.read()?;
        let (changes, mut changed) = mpsc::unbounded_channel();
        let link = Arc::new(Link::new());
        let (book, targets) = Book::new(&self.dir, self.first.clone(), self.address.clone());
        let book: Arc<dyn Connections> = Arc::new(book);
        ctx.on::<ConnectionsWatch>(move |question: Arc<ConnectionsWatch>| {
            let _ = question.answer.send(book.clone());
            async { Ok(()) }
        })?;
        // Nobody can ask before the first try has a result.
        let last = watch::Sender::new(LinkChanged {
            connection: self.first.name.clone(),
            state: LinkState::Connected,
        });
        let current = last.subscribe();
        ctx.on::<LinkWatch>(move |question: Arc<LinkWatch>| {
            let _ = question.answer.send(current.clone());
            async { Ok(()) }
        })?;
        let services = link.services();
        ctx.on::<ServicesWatch>(move |question: Arc<ServicesWatch>| {
            let services = services.clone();
            let _ = question.answer.send(services);
            async { Ok(()) }
        })?;
        let emitter = ctx.clone();
        // Not in the task of the connection: a handler can use the connection.
        ctx.spawn(async move {
            while let Some((change, done)) = changed.recv().await {
                let change: LinkChanged = change;
                last.send_replace(change.clone());
                emitter.emit(change).await;
                // The link waits for the handlers before it connects to a new server.
                if let Some(done) = done {
                    let _: Result<(), ()> = tokio::sync::oneshot::Sender::send(done, ());
                }
            }
        })?;
        let (work, stop) = (link.clone().run(targets, changes), ctx.cancel_token());
        let ending = link.clone();
        ctx.spawn(async move {
            tokio::select! {
                () = work => {}
                () = stop.cancelled() => ending.stop("the plugin `rpc-client` stopped"),
            }
        })?;
        // So that the first calls do not fail only because they are early.
        link.tried().await;
        let wire = Arc::new(rpc_protocol::Remote(Wire(link.clone())));
        ctx.provide::<dyn WorkspaceService>(wire.clone())?;
        ctx.provide::<dyn TerminalService>(wire.clone())?;
        ctx.provide::<dyn ShellJobs>(wire.clone())?;
        let for_jobs: Arc<dyn ShellJobs> = wire;
        ctx.on::<JobsWatch>(move |question: Arc<JobsWatch>| {
            let _ = question.answer.send(for_jobs.clone());
            async { Ok(()) }
        })?;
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
