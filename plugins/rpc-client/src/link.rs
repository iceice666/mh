use std::sync::Arc;
use std::time::{Duration, SystemTime};

use contract_remote::{LinkChanged, LinkState};
use rpc_protocol::{
    Alive, CONNECT_TIMEOUT, MAX_READ, SERVICES_HEADER, SILENCE, TokenFile, VERSION, VERSION_HEADER,
};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio_tungstenite::tungstenite::client::ClientRequestBuilder;
use tokio_tungstenite::tungstenite::http::{HeaderMap, StatusCode, Uri};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error, handshake};
use tokio_tungstenite::{WebSocketStream, client_async_with_config};

use crate::book::Target;
use crate::connection::Connection;

const FIRST_WAIT: Duration = Duration::from_millis(500);
const LONGEST_WAIT: Duration = Duration::from_secs(15);

pub type Socket = WebSocketStream<Alive<TcpStream>>;

/// The changes for the plugins. The sender of a change can wait until all handlers
/// have ended.
pub type Changes = mpsc::UnboundedSender<(LinkChanged, Option<oneshot::Sender<()>>)>;

/// Where the server is, and how to get in.
#[derive(Clone, Debug)]
pub struct Address {
    uri: Uri,
    host: String,
    port: u16,
    pub token: TokenFile,
}

impl Address {
    pub fn new(url: &str, token: TokenFile) -> Result<Self, String> {
        let uri: Uri = url
            .parse()
            .map_err(|e| format!("`url` is not a URL: {e}"))?;
        if uri.scheme_str() != Some("ws") {
            return Err(
                "`url` must begin with `ws://`: mh has no TLS, use an SSH tunnel or Tailscale"
                    .to_string(),
            );
        }
        let (Some(host), Some(port)) = (uri.host(), uri.port_u16()) else {
            return Err("`url` needs a host and a port".to_string());
        };
        Ok(Self {
            // An IPv6 address has brackets in a URL.
            host: host.trim_matches(['[', ']']).to_string(),
            port,
            uri: uri.clone(),
            token,
        })
    }

    /// Returns the connection and the names of the Services that it offers.
    async fn connect(&self) -> Result<(Socket, Vec<String>), Problem> {
        let other = |error: String| {
            let uri = &self.uri;
            Problem::Other(format!("cannot connect to {uri}: {error}"))
        };
        // Each time, so that a new token works without a restart.
        let token = self
            .token
            .read()
            .map_err(|e| Problem::Other(e.to_string()))?;
        let request = ClientRequestBuilder::new(self.uri.clone())
            .with_header("Authorization", format!("Bearer {}", token.expose()))
            .with_header(VERSION_HEADER, VERSION);
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_READ))
            .max_frame_size(Some(MAX_READ));
        let connect = async {
            let socket = TcpStream::connect((&*self.host, self.port)).await?;
            socket.set_nodelay(true)?;
            let socket = Alive::new(socket, SILENCE);
            client_async_with_config(request, socket, Some(config)).await
        };
        let connected = tokio::time::timeout(CONNECT_TIMEOUT, connect).await;
        let (socket, response) = match connected {
            Ok(Ok(connected)) => connected,
            Ok(Err(Error::Http(refusal))) => {
                return Err(match (refusal.status(), version(refusal.headers())) {
                    (StatusCode::UPGRADE_REQUIRED, Some(server)) => Problem::Version(server),
                    (StatusCode::UNAUTHORIZED, _) => {
                        let file = self.token.path().display();
                        other(format!("the server refuses the token in {file}"))
                    }
                    (status, _) => other(format!("the server answers {status}")),
                });
            }
            Ok(Err(error)) => return Err(other(error.to_string())),
            Err(_) => return Err(other("the server does not answer".to_string())),
        };
        match version(response.headers()) {
            Some(server) if server == VERSION => Ok((socket, services(&response))),
            Some(server) => Err(Problem::Version(server)),
            None => Err(other("this is not a server of mh".to_string())),
        }
    }
}

fn version(headers: &HeaderMap) -> Option<String> {
    let version = headers.get(VERSION_HEADER)?.to_str().ok()?;
    Some(version.to_string())
}

fn services(response: &handshake::client::Response) -> Vec<String> {
    let names = response.headers().get(SERVICES_HEADER);
    let names = names.and_then(|names| names.to_str().ok());
    let names = names.unwrap_or_default().split(',');
    names.map(str::to_string).collect()
}

enum Problem {
    /// The version of the server.
    Version(String),
    Other(String),
}

#[derive(Clone)]
pub enum State {
    /// Nothing was tried yet.
    New,
    Up(Arc<Connection>),
    /// There will be another try.
    Down(String),
    /// There will be none with this server: the versions do not fit.
    Unusable(String),
    /// There will be none at all.
    Stopped(String),
}

/// The connection to the server, over all interruptions.
pub struct Link {
    state: watch::Sender<State>,
    /// The Services that the server of now offers. Empty while there is no connection.
    services: watch::Sender<Vec<String>>,
}

impl Link {
    pub fn new() -> Self {
        Self {
            state: watch::Sender::new(State::New),
            services: watch::Sender::new(Vec::new()),
        }
    }

    /// The Services of the server of now: the list from the handshake, now and when the
    /// connection or the server changes.
    pub fn services(&self) -> watch::Receiver<Vec<String>> {
        self.services.subscribe()
    }

    /// Waits for the result of the first try.
    pub async fn tried(&self) {
        let mut state = self.state.subscribe();
        let _ = state.wait_for(|s| !matches!(s, State::New)).await;
    }

    pub fn stop(&self, why: &str) {
        self.state.send_replace(State::Stopped(why.to_string()));
    }

    /// The connection of now, or why there is none.
    pub fn connection(&self) -> Result<Arc<Connection>, String> {
        match &*self.state.borrow() {
            State::Up(connection) => Ok(connection.clone()),
            State::New => Err("there is no connection to the server yet".to_string()),
            State::Down(why) | State::Unusable(why) | State::Stopped(why) => Err(why.clone()),
        }
    }

    /// Waits for a connection. `None` when there will be none.
    pub async fn up(&self) -> Option<Arc<Connection>> {
        let mut state = self.state.subscribe();
        let is_known = |state: &State| matches!(state, State::Up(_) | State::Stopped(_));
        match &*state.wait_for(is_known).await.ok()? {
            State::Up(connection) => Some(connection.clone()),
            _ => None,
        }
    }

    /// Keeps a connection to the server that `targets` names.
    pub async fn run(self: Arc<Self>, mut targets: watch::Receiver<Target>, changes: Changes) {
        let mut target = targets.borrow_and_update().clone();
        loop {
            let changed = tokio::select! {
                // The versions do not fit. Only another server can help.
                () = self.serve(&target, &changes) => targets.changed().await,
                changed = targets.changed() => changed,
            };
            if changed.is_err() {
                return;
            }
            self.services.send_replace(Vec::new());
            target = targets.borrow_and_update().clone();
            let error = format!("switches to the server `{}`", target.name);
            self.state.send_replace(State::Down(error.clone()));
            // Everybody lets go of what belongs to the server of before, and only then
            // something of the new one can arrive.
            let since = SystemTime::now();
            let change = LinkChanged {
                connection: target.name.clone(),
                state: LinkState::Reconnecting { since, error },
            };
            let (done, heard) = oneshot::channel();
            if changes.send((change, Some(done))).is_ok() {
                let _ = heard.await;
            }
        }
    }

    /// Connects again and again, until the versions do not fit.
    async fn serve(&self, target: &Target, changes: &Changes) {
        let address = &target.address;
        // An error means that the plugin is stopping.
        let tell = |state| {
            let connection = target.name.clone();
            drop(changes.send((LinkChanged { connection, state }, None)));
        };
        let mut is_down = false;
        let mut wait = FIRST_WAIT;
        loop {
            let error = match address.connect().await {
                Ok((socket, services)) => {
                    self.services.send_replace(services.clone());
                    let (connection, waiting) = Connection::new(services);
                    self.state.send_replace(State::Up(connection.clone()));
                    tell(LinkState::Connected);
                    tracing::info!("connected to the server");
                    (is_down, wait) = (false, FIRST_WAIT);
                    let why = connection.run(socket, waiting).await;
                    format!("lost the connection to the server: {why}")
                }
                Err(Problem::Version(server)) => {
                    let client = VERSION.to_string();
                    let why = format!(
                        "the server speaks version {server} of the protocol, and this mh \
                         version {client}: use the same mh on both sides"
                    );
                    tracing::error!("{why}");
                    self.services.send_replace(Vec::new());
                    self.state.send_replace(State::Unusable(why));
                    return tell(LinkState::Incompatible { client, server });
                }
                Err(Problem::Other(error)) => error,
            };
            self.services.send_replace(Vec::new());
            self.state.send_replace(State::Down(error.clone()));
            if !is_down {
                is_down = true;
                tracing::warn!("{error}");
                let since = SystemTime::now();
                tell(LinkState::Reconnecting { since, error });
            }
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(LONGEST_WAIT);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let address = |url| Address::new(url, TokenFile::new(None, "/".as_ref()));
        assert_eq!(address("ws://[::1]:7400").unwrap().host, "::1");
        for url in ["wss://a:1", "http://a:1", "ws://a", "a:1", ""] {
            assert!(address(url).is_err(), "{url}");
        }
    }
}
