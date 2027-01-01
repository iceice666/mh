//! A narrow same-origin phone API. TLS terminates at a trusted VPN proxy;
//! the HTTP listener cannot be configured to listen outside loopback.
mod api;
pub mod auth;
mod events;
mod http;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use contract_agent::AgentService;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use mh_core::{Context, Manifest, Plugin, async_trait};
use mh_profile::{ConfigError, PluginConfig};
use serde::Deserialize;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use url::Url;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    bind: SocketAddr,
    origin: String,
    roots: Vec<PathBuf>,
}

impl Settings {
    fn validate(&mut self) -> anyhow::Result<()> {
        ensure!(
            self.bind.ip().is_loopback() && self.bind.port() != 0,
            "bind must be a loopback address with a nonzero port"
        );
        let url = Url::parse(&self.origin)?;
        ensure!(
            url.scheme() == "https" && url.origin().ascii_serialization() == self.origin,
            "origin must be a canonical HTTPS origin without a trailing slash, credentials or path"
        );
        ensure!(
            !self.roots.is_empty(),
            "at least one project root is required"
        );
        for root in &mut self.roots {
            ensure!(
                root.is_absolute() && root.is_dir(),
                "expected an absolute project directory: {}",
                root.display()
            );
            *root = root.canonicalize()?;
            ensure!(
                root.parent().is_some() && root.to_str().is_some(),
                "invalid project root"
            );
        }
        Ok(())
    }
}

pub struct RemoteWeb {
    settings: Settings,
    data: PathBuf,
}

impl RemoteWeb {
    pub fn new(config: &PluginConfig<'_>, data: &Path) -> Result<Self, ConfigError> {
        let mut settings: Settings = config.parse()?;
        settings
            .validate()
            .map_err(|e| config.error(e.to_string()))?;
        Ok(Self {
            settings,
            data: data.into(),
        })
    }
}

struct Server {
    agent: Arc<dyn AgentService>,
    devices: auth::Devices,
    origin: String,
    roots: Vec<PathBuf>,
}
type Web = Arc<Server>;

#[async_trait]
impl Plugin for RemoteWeb {
    fn manifest(&self) -> Manifest {
        Manifest::new("remote-web").requires::<dyn AgentService>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let router = http::router(Arc::new(Server {
            agent: ctx.require::<dyn AgentService>()?,
            devices: auth::Devices::new(&self.data)?,
            origin: self.settings.origin.clone(),
            roots: self.settings.roots.clone(),
        }));
        let bind = self.settings.bind;
        let listener = TcpListener::bind(bind)
            .await
            .with_context(|| format!("cannot listen on {bind}"))?;
        let spawner = ctx.clone();
        let stop = ctx.cancel_token();
        ctx.spawn(async move {
            // Own even stalled HTTP connections in the plugin scope. Closing
            // them drops only subscriptions, never the daemon's turn.
            let slots = Arc::new(Semaphore::new(64));
            loop {
                let accepted = tokio::select! {
                    () = stop.cancelled() => return,
                    result = listener.accept() => result,
                };
                let Ok((socket, _)) = accepted else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let Ok(slot) = slots.clone().try_acquire_owned() else {
                    continue;
                };
                let service = TowerToHyperService::new(router.clone());
                let gone = stop.clone();
                let _ = spawner.spawn(async move {
                    let _slot = slot;
                    let mut builder = http1::Builder::new();
                    builder
                        .timer(TokioTimer::new())
                        .header_read_timeout(Duration::from_secs(15));
                    tokio::select! {
                        () = gone.cancelled() => {},
                        _ = builder.serve_connection(TokioIo::new(socket),service) => {},
                    }
                });
            }
        })?;
        tracing::info!(%bind,"mobile web waiting for local HTTPS proxy");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_with_explicit_https_and_roots() {
        PluginConfig::assert_no_unknown_fields::<Settings>(
            "bind='127.0.0.1:8888'\norigin='https://mh.test'\nroots=['/tmp']",
        );
        let mut s = Settings {
            bind: "127.0.0.1:8888".parse().unwrap(),
            origin: String::new(),
            roots: vec![std::env::temp_dir()],
        };
        for bad in [
            "http://mh.test",
            "https://user@mh.test",
            "https://mh.test/a",
            "https://mh.test?key=x",
        ] {
            s.origin = bad.into();
            assert!(s.validate().is_err());
        }
        s.origin = "https://mh.test".into();
        s.validate().unwrap();
        s.bind = "0.0.0.0:8888".parse().unwrap();
        assert!(s.validate().is_err());
        s.bind = "[::1]:8888".parse().unwrap();
        s.roots.clear();
        assert!(s.validate().is_err());
    }
}
