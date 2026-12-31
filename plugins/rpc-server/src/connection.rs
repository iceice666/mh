use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use contract_agent::{AGENT_SERVICE, AgentService};
use contract_auth::{AUTH_SERVICE, AuthService};
use contract_terminal::{TERMINAL_SERVICE, TerminalService};
use contract_tools::{ShellJobs, TOOLS_JOBS};
use contract_ui::{UI_FEED, UiFeed};
use contract_workspace::{WORKSPACE_SERVICE, WorkspaceService};
use futures_util::stream::{BoxStream, FuturesUnordered};
use futures_util::{SinkExt as _, StreamExt as _};
use mh_core::CancellationToken;
use rpc_protocol::{
    Alive, CONNECT_TIMEOUT, MAX_MESSAGE, MAX_READ, Request, SERVICES_HEADER, SILENCE,
    ServerMessage, Subscribed, VERSION, VERSION_HEADER, WireError, code,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server;
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{WebSocketStream, accept_hdr_async_with_config};

/// The requests and subscriptions of one client that run at the same time.
const MAX_RUNNING: usize = 1024;
/// The messages that wait for the network. When there are more, the subscriptions are
/// not asked for new events. They can catch up later by themselves.
const WAITING: usize = 64;

pub struct Server {
    pub agent: Option<Arc<dyn AgentService>>,
    pub auth: Option<Arc<dyn AuthService>>,
    pub ui: Option<Arc<dyn UiFeed>>,
    pub workspace: Option<Arc<dyn WorkspaceService>>,
    pub terminal: Option<Arc<dyn TerminalService>>,
    pub jobs: Option<Arc<dyn ShellJobs>>,
    /// The hash of the token. Its comparison says nothing about the token.
    pub token: [u8; 32],
    pub allow_remote_import: bool,
}

/// The side of one client that its requests see.
pub struct Client {
    pub peer: SocketAddr,
    out: mpsc::Sender<String>,
    subs: Mutex<HashMap<u64, CancellationToken>>,
    next: AtomicU64,
}

#[cfg(test)]
impl Client {
    /// A client at this address, and what the server sends to it.
    pub fn at(peer: SocketAddr) -> (Self, mpsc::Receiver<String>) {
        let (out, sent) = mpsc::channel(WAITING);
        let client = Self {
            peer,
            out,
            subs: Mutex::default(),
            next: AtomicU64::new(0),
        };
        (client, sent)
    }
}

impl Server {
    pub fn exports(&self, service: &str) -> bool {
        (service == AGENT_SERVICE && self.agent.is_some())
            || (service == AUTH_SERVICE && self.auth.is_some())
            || (service == UI_FEED && self.ui.is_some())
            || (service == WORKSPACE_SERVICE && self.workspace.is_some())
            || (service == TERMINAL_SERVICE && self.terminal.is_some())
            || (service == TOOLS_JOBS && self.jobs.is_some())
    }

    pub async fn connection(&self, socket: TcpStream, peer: SocketAddr) {
        // Many messages are small, and somebody waits for each.
        let _ = socket.set_nodelay(true);
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_READ))
            .max_frame_size(Some(MAX_READ));
        let accept = accept_hdr_async_with_config(
            Alive::new(socket, SILENCE),
            |request: &server::Request, response| self.check(request, response),
            Some(config),
        );
        let socket = match tokio::time::timeout(CONNECT_TIMEOUT, accept).await {
            Ok(Ok(socket)) => socket,
            Ok(Err(error)) => {
                tracing::warn!(%peer, %error, "a client was refused");
                return;
            }
            Err(_) => return tracing::warn!(%peer, "a client did not finish the handshake"),
        };
        tracing::info!(%peer, "a client connected");
        let why = self.talk(socket, peer).await;
        tracing::info!(%peer, why, "a client left");
    }

    #[allow(clippy::result_large_err)] // The type is from the library.
    fn check(
        &self,
        request: &server::Request,
        mut response: server::Response,
    ) -> Result<server::Response, server::ErrorResponse> {
        let refuse = |status, message: String| {
            let mut refusal = server::ErrorResponse::new(Some(message));
            *refusal.status_mut() = status;
            let version = HeaderValue::from_static(VERSION);
            refusal.headers_mut().insert(VERSION_HEADER, version);
            refusal
        };
        let header = |name: &str| request.headers().get(name)?.to_str().ok();
        let token = header("authorization").and_then(|value| value.strip_prefix("Bearer "));
        if !token.is_some_and(|token| <[u8; 32]>::from(Sha256::digest(token)) == self.token) {
            return Err(refuse(StatusCode::UNAUTHORIZED, "wrong token".to_string()));
        }
        let theirs = header(VERSION_HEADER).unwrap_or("none");
        if theirs != VERSION {
            tracing::warn!(client = theirs, server = VERSION, "different versions");
            let message = format!("the server has version {VERSION} of the protocol");
            return Err(refuse(StatusCode::UPGRADE_REQUIRED, message));
        }
        let services = [
            AGENT_SERVICE,
            AUTH_SERVICE,
            UI_FEED,
            WORKSPACE_SERVICE,
            TERMINAL_SERVICE,
            TOOLS_JOBS,
        ];
        let services = services.into_iter().filter(|name| self.exports(name));
        let services = services.collect::<Vec<_>>().join(",");
        let headers = response.headers_mut();
        headers.insert(VERSION_HEADER, HeaderValue::from_static(VERSION));
        if let Ok(services) = HeaderValue::from_str(&services) {
            headers.insert(SERVICES_HEADER, services);
        }
        Ok(response)
    }

    /// Returns why the connection ended.
    async fn talk(&self, socket: WebSocketStream<Alive<TcpStream>>, peer: SocketAddr) -> String {
        let (mut sink, mut messages) = socket.split();
        let (out, mut waiting) = mpsc::channel::<String>(WAITING);
        let client = Client {
            peer,
            out,
            subs: Mutex::default(),
            next: AtomicU64::new(1),
        };
        let write = async {
            while let Some(text) = waiting.recv().await {
                if let Err(error) = sink.send(Message::text(text)).await {
                    return error.to_string();
                }
            }
            unreachable!("`client` holds a sender")
        };
        let read = async {
            // A request that has begun is finished by the Service, also when the client
            // is gone and this is dropped.
            let mut running = FuturesUnordered::new();
            loop {
                tokio::select! {
                    message = messages.next() => match message {
                        Some(Ok(Message::Text(text))) => {
                            let is_full = running.len() >= MAX_RUNNING;
                            running.push(self.request(&client, text.to_string(), is_full));
                        }
                        Some(Ok(Message::Close(_))) | None => return "it said goodbye".to_string(),
                        Some(Ok(Message::Binary(_))) => return "it sent binary data".to_string(),
                        // The library answers a ping.
                        Some(Ok(_)) => {}
                        Some(Err(error)) => return error.to_string(),
                    },
                    Some(()) = running.next(), if !running.is_empty() => {}
                }
            }
        };
        tokio::select! {
            why = read => why,
            why = write => why,
        }
    }

    async fn request(&self, client: &Client, text: String, is_full: bool) {
        #[derive(Deserialize)]
        struct OnlyId {
            id: u64,
        }
        let refusal = if text.len() > MAX_MESSAGE {
            Some(WireError::too_large())
        } else if is_full {
            let message = "this client has too many requests and subscriptions";
            Some(WireError::new(code::TOO_MANY, message))
        } else {
            None
        };
        let request = match (refusal, serde_json::from_str::<OnlyId>(&text)) {
            (_, Err(_)) => {
                return tracing::warn!(peer = %client.peer, "a message is not a request");
            }
            (Some(error), Ok(OnlyId { id })) => return client.fail(id, error).await,
            (None, Ok(OnlyId { id })) => match serde_json::from_str::<Request>(&text) {
                Ok(request) => request,
                // Without the text of the error: it could quote a token.
                Err(_) => {
                    let error = WireError::new(code::INVALID_PARAMS, "this is not a request");
                    return client.fail(id, error).await;
                }
            },
        };
        drop(text);
        self.dispatch(client, request).await;
    }
}

impl Client {
    fn subs(&self) -> std::sync::MutexGuard<'_, HashMap<u64, CancellationToken>> {
        self.subs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns whether it was small enough. An error of the channel means that the
    /// connection is over, and then this is dropped soon.
    async fn send(&self, message: &ServerMessage<impl Serialize>) -> bool {
        match serde_json::to_string(message) {
            Ok(text) if text.len() <= MAX_MESSAGE => {
                let _ = self.out.send(text).await;
                true
            }
            Ok(_) => false,
            Err(error) => {
                tracing::error!(%error, "a message cannot be written as JSON");
                false
            }
        }
    }

    pub async fn fail(&self, id: u64, error: WireError) {
        self.send(&ServerMessage::<()>::Error { id, error }).await;
    }

    pub async fn reply(&self, id: u64, result: Result<impl Serialize, WireError>) {
        match result {
            Ok(result) => {
                if !self.send(&ServerMessage::Result { id, result }).await {
                    self.fail(id, WireError::too_large()).await;
                }
            }
            Err(error) => self.fail(id, error).await,
        }
    }

    /// Sends the number of the subscription, and then its events until it ends.
    pub async fn follow<T: Serialize>(&self, id: u64, mut events: BoxStream<'static, T>) {
        let sub = self.next.fetch_add(1, Ordering::Relaxed);
        let stop = CancellationToken::new();
        self.subs().insert(sub, stop.clone());
        self.reply(id, Ok(Subscribed { sub })).await;
        let work = async {
            while let Some(event) = events.next().await {
                if !self.send(&ServerMessage::Event { sub, event }).await {
                    tracing::error!(sub, "an event is too large for a message");
                    return code::TOO_LARGE;
                }
            }
            code::CLOSED
        };
        tokio::select! {
            end = work => {
                let end = end.to_string();
                self.send(&ServerMessage::<()>::End { sub, end }).await;
            }
            // The client does not wait for more.
            () = stop.cancelled() => {}
        }
        self.subs().remove(&sub);
    }

    pub fn unsubscribe(&self, sub: u64) {
        if let Some(stop) = self.subs().get(&sub) {
            stop.cancel();
        }
    }
}
