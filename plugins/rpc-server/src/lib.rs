//! Offers Services of this process to remote clients, over WebSocket.
//!
//! The specification is `plans/remote.md`. There is no TLS: use an SSH tunnel or
//! Tailscale.

mod connection;
mod dispatch;

use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use contract_agent::AgentService;
use contract_auth::AuthService;
use contract_terminal::TerminalService;
use contract_tools::ShellJobs;
use contract_ui::UiFeed;
use contract_workspace::WorkspaceService;
use mh_core::{Context, Manifest, Plugin, async_trait};
use mh_profile::{ConfigError, PluginConfig};
use rpc_protocol::TokenFile;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use tokio::net::TcpListener;

use crate::connection::Server;

const PORT: u16 = 7400;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    /// Only this machine can connect by default.
    #[serde(default = "loopback")]
    bind: SocketAddr,
    token_file: Option<String>,
    export: Vec<Export>,
    /// Credentials contain a refresh token, and mh does not encrypt the connection.
    #[serde(default)]
    allow_remote_credential_import: bool,
}

fn loopback() -> SocketAddr {
    (Ipv4Addr::LOCALHOST, PORT).into()
}

/// The Services that a client can use from outside, by their names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
enum Export {
    #[serde(rename = "agent.service")]
    Agent,
    #[serde(rename = "auth.service")]
    Auth,
    #[serde(rename = "ui.feed")]
    Ui,
    #[serde(rename = "workspace.service")]
    Workspace,
    /// This gives a shell to everybody who can connect.
    #[serde(rename = "terminal.service")]
    Terminal,
    /// The background commands of the sessions. Optional like the other exports.
    #[serde(rename = "tools.jobs")]
    Jobs,
}

pub struct RpcServer {
    settings: Settings,
    token: TokenFile,
}

impl RpcServer {
    /// `dir` is the config directory of mh.
    pub fn new(config: &PluginConfig<'_>, dir: &Path) -> Result<Self, ConfigError> {
        let settings: Settings = config.parse()?;
        if settings.export.is_empty() {
            return Err(config.error("`export` names no Service"));
        }
        let token = TokenFile::new(settings.token_file.as_deref(), dir);
        Ok(Self { settings, token })
    }

    /// Where clients connect.
    pub fn address(&self) -> SocketAddr {
        self.settings.bind
    }

    fn exports(&self, service: Export) -> bool {
        self.settings.export.contains(&service)
    }
}

#[async_trait]
impl Plugin for RpcServer {
    fn manifest(&self) -> Manifest {
        let mut manifest = Manifest::new("rpc-server");
        if self.exports(Export::Agent) {
            manifest = manifest.requires::<dyn AgentService>();
        }
        if self.exports(Export::Auth) {
            manifest = manifest.requires::<dyn AuthService>();
        }
        if self.exports(Export::Ui) {
            manifest = manifest.requires::<dyn UiFeed>();
        }
        if self.exports(Export::Workspace) {
            manifest = manifest.requires::<dyn WorkspaceService>();
        }
        if self.exports(Export::Terminal) {
            manifest = manifest.requires::<dyn TerminalService>();
        }
        if self.exports(Export::Jobs) {
            manifest = manifest.requires::<dyn ShellJobs>();
        }
        manifest
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        if self.token.create()? {
            let path = self.token.path().display();
            tracing::info!(%path, "made a token for the clients");
        }
        let token = self.token.read()?;
        let server = Arc::new(Server {
            agent: match self.exports(Export::Agent) {
                true => Some(ctx.require::<dyn AgentService>()?),
                false => None,
            },
            auth: match self.exports(Export::Auth) {
                true => Some(ctx.require::<dyn AuthService>()?),
                false => None,
            },
            ui: match self.exports(Export::Ui) {
                true => Some(ctx.require::<dyn UiFeed>()?),
                false => None,
            },
            workspace: match self.exports(Export::Workspace) {
                true => Some(ctx.require::<dyn WorkspaceService>()?),
                false => None,
            },
            terminal: match self.exports(Export::Terminal) {
                true => Some(ctx.require::<dyn TerminalService>()?),
                false => None,
            },
            jobs: match self.exports(Export::Jobs) {
                true => Some(ctx.require::<dyn ShellJobs>()?),
                false => None,
            },
            token: Sha256::digest(token.expose()).into(),
            allow_remote_import: self.settings.allow_remote_credential_import,
        });
        let bind = self.settings.bind;
        let listener = TcpListener::bind(bind)
            .await
            .with_context(|| format!("cannot listen on {bind}"))?;
        tracing::info!(%bind, "waits for clients");
        let (stop, spawner) = (ctx.cancel_token(), ctx.clone());
        ctx.spawn(async move {
            loop {
                let accepted = tokio::select! {
                    accepted = listener.accept() => accepted,
                    () = stop.cancelled() => return,
                };
                match accepted {
                    Ok((socket, peer)) => {
                        let (server, stop) = (server.clone(), stop.clone());
                        let connection = async move {
                            tokio::select! {
                                () = server.connection(socket, peer) => {}
                                () = stop.cancelled() => {}
                            }
                        };
                        // An error means that the plugin is stopping.
                        let _ = spawner.spawn(connection);
                    }
                    Err(error) => {
                        // There can be too many open files for a moment.
                        tracing::warn!(%error, "cannot take a connection");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_settings_are_refused() {
        PluginConfig::assert_no_unknown_fields::<Settings>(
            "bind = \"[::1]:1\"\ntoken_file = \"t\"\n\
             export = [\"agent.service\", \"workspace.service\", \"terminal.service\", \"tools.jobs\"]\n\
             allow_remote_credential_import = true",
        );
    }
}
