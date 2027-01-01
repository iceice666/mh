//! `rpc-client` against `rpc-server`, over a connection that can be cut.

mod common;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use auth_siwc::AuthSiwc;
use common::remote::{Proxy, TOKEN, free_addr, plugins, rpc_server};
use common::{App, FakeLlm, PromptNow, Step, app, input, key, opts, plugin, soon, text};
use contract_agent::{
    AgentError, AgentService, LiveEvent, Seq, SessionEvent, SessionId, SessionItem, SessionListItem,
};
use contract_auth::{
    AuthError, AuthService, CredentialRecord, Credentials, HostId, ProviderId, Secret, Tokens,
};
use contract_remote::{
    Connection, ConnectionName, Connections, ConnectionsError, ConnectionsWatch, LinkChanged,
    LinkState, LinkWatch,
};
use contract_ui::{Action, Command, DataContribution, StatusItem, UiError, UiFeed, UiRegistry};
use futures_util::{SinkExt as _, StreamExt as _};
use mh_cli::launch;
use mh_core::{Manifest, Runtime};
use mh_profile::Paths;
use rpc_protocol::{MAX_MESSAGE, SERVICES_HEADER, VERSION, VERSION_HEADER};
use serde_json::{Value, json};
use siwc::{Endpoints, Siwc, now};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::ClientRequestBuilder;
use tokio_tungstenite::tungstenite::{Error, Message};
use tokio_tungstenite::{WebSocketStream, client_async};

struct Client {
    runtime: Runtime,
    agent: Arc<dyn AgentService>,
    auth: Arc<dyn AuthService>,
    ui: Arc<dyn UiFeed>,
    changes: Arc<Mutex<Vec<LinkState>>>,
    connections: Arc<dyn Connections>,
    /// The config directory.
    config: PathBuf,
    /// What happened, in its order: the changes of the link with the name of the
    /// server, and what a test adds.
    order: Arc<Mutex<Vec<String>>>,
}

impl Client {
    async fn start(dir: &Path, addr: SocketAddr) -> Self {
        let text = format!(
            "[profile]\nplugins = [\"rpc-client\"]\n[plugin.rpc-client]\nurl = \"ws://{addr}\"\n"
        );
        let mut plugins = plugins(&dir.join("client"), &text);
        let changes = Arc::new(Mutex::new(Vec::new()));
        let order = Arc::new(Mutex::new(Vec::new()));
        let (seen, happened) = (changes.clone(), order.clone());
        plugins.push(plugin(Manifest::new("listener"), move |ctx| {
            let (seen, happened) = (seen.clone(), happened.clone());
            async move {
                ctx.on::<LinkChanged>(move |change: Arc<LinkChanged>| {
                    let (seen, happened) = (seen.clone(), happened.clone());
                    async move {
                        let (kind, is_switch) = match &change.state {
                            LinkState::Connected => ("up", false),
                            LinkState::Reconnecting { error, .. } => {
                                ("down", error.contains("switches"))
                            }
                            LinkState::Incompatible { .. } => ("unusable", false),
                        };
                        // A slow handler: the client has to wait for it.
                        if is_switch {
                            tokio::time::sleep(Duration::from_millis(200)).await;
                        }
                        let line = format!("{} {kind}", change.connection);
                        happened.lock().unwrap().push(line);
                        seen.lock().unwrap().push(change.state.clone());
                        Ok(())
                    }
                })?;
                Ok(())
            }
        }));
        let services = Arc::new(Mutex::new(None));
        let cell = services.clone();
        let manifest = Manifest::new("services")
            .requires::<dyn AgentService>()
            .requires::<dyn AuthService>()
            .requires::<dyn UiFeed>();
        plugins.push(plugin(manifest, move |ctx| {
            let cell = cell.clone();
            async move {
                let (answer, mut answers) = mpsc::unbounded_channel();
                ctx.emit(ConnectionsWatch { answer }).await;
                *cell.lock().unwrap() = Some((
                    ctx.require::<dyn AgentService>()?,
                    ctx.require::<dyn AuthService>()?,
                    ctx.require::<dyn UiFeed>()?,
                    answers.try_recv().expect("the client has connections"),
                ));
                Ok(())
            }
        }));
        let runtime = launch(Runtime::new(), plugins).await.unwrap();
        let (agent, auth, ui, connections) = services.lock().unwrap().take().unwrap();
        Self {
            runtime,
            agent,
            auth,
            ui,
            changes,
            connections,
            config: Paths::under(&dir.join("client")).config,
            order,
        }
    }

    async fn until(&self, what: impl Fn(&[LinkState]) -> bool) {
        until(|| what(&self.changes.lock().unwrap())).await;
    }

    async fn until_down(&self) {
        self.until(|all| matches!(all.last(), Some(LinkState::Reconnecting { .. })))
            .await;
    }

    /// Waits for a connection to this server, after the first `from` things that
    /// happened.
    async fn until_at(&self, name: &str, from: usize) {
        let wanted = format!("{name} up");
        until(|| self.order.lock().unwrap()[from..].contains(&wanted)).await;
    }

    async fn until_up(&self) {
        self.until(|all| all.last() == Some(&LinkState::Connected))
            .await;
    }

    /// Keeps everything that a subscription sends.
    async fn watch(&self, session: &SessionId) -> Watch {
        let mut events = self.agent.subscribe(session.clone(), None).await.unwrap();
        let items = Arc::new(Mutex::new(Vec::new()));
        let seen = items.clone();
        tokio::spawn(async move {
            while let Some(item) = events.next().await {
                seen.lock().unwrap().push(item);
            }
        });
        Watch(items)
    }
}

async fn until(is_true: impl Fn() -> bool) {
    soon(async {
        while !is_true() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

struct Watch(Arc<Mutex<Vec<SessionItem>>>);

impl Watch {
    async fn until(&self, what: impl Fn(&[SessionItem]) -> bool) {
        until(|| what(&self.0.lock().unwrap())).await;
    }

    async fn until_turns_ended(&self, n: usize) {
        let has_ended = |item: &&SessionItem| match item {
            SessionItem::Durable { event, .. } => matches!(event, SessionEvent::TurnEnded { .. }),
            _ => false,
        };
        self.until(|all| all.iter().filter(has_ended).count() == n)
            .await;
    }

    fn durable(&self) -> Vec<(Seq, SessionEvent)> {
        durable(&self.0.lock().unwrap())
    }
}

fn durable(items: &[SessionItem]) -> Vec<(Seq, SessionEvent)> {
    let durable = items.iter().filter_map(|item| match item {
        SessionItem::Durable { seq, event, .. } => Some((*seq, event.clone())),
        _ => None,
    });
    durable.collect()
}

/// The text of the running reply, put together from the snapshots and the live events.
fn live_text(items: &[SessionItem]) -> String {
    let mut whole = String::new();
    for item in items {
        match item {
            SessionItem::Snapshot(reply) => {
                whole = reply.as_ref().map_or(String::new(), |r| r.text.clone());
            }
            SessionItem::Live(LiveEvent::AssistantDelta { offset, text, .. }) => {
                assert!(*offset as usize <= whole.len(), "a gap in the text");
                whole.truncate(*offset as usize);
                whole.push_str(text);
            }
            _ => {}
        }
    }
    whole
}

/// What is in the log of the server.
async fn log(app: &App, session: &SessionId) -> Vec<(Seq, SessionEvent)> {
    let mut events = app.agent.subscribe(session.clone(), None).await.unwrap();
    let mut items = Vec::new();
    loop {
        match soon(events.next()).await.unwrap() {
            SessionItem::Snapshot(_) => return durable(&items),
            item => items.push(item),
        }
    }
}

fn is_transport<T>(result: Result<T, AgentError>) -> bool {
    matches!(result, Err(AgentError::Transport(_)))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cut_in_a_turn() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let (second, parts) = mpsc::unbounded_channel();
    let (third, more) = mpsc::unbounded_channel();
    llm.push([
        Step::Reply(vec![text("first")]),
        Step::Slow(parts),
        Step::Slow(more),
    ]);
    let addr = free_addr();
    let app = app(
        dir.path(),
        llm,
        rpc_server(dir.path(), addr, "agent.service"),
    )
    .await;
    let proxy = Proxy::start(addr).await;
    let client = Client::start(dir.path(), proxy.addr).await;

    let session = client.agent.create_session(opts(), key("s")).await.unwrap();
    let watch = client.watch(&session).await;
    let prompt = |name: &'static str| {
        client
            .agent
            .prompt_now(session.clone(), input(name), key(name))
    };
    prompt("one").await.unwrap();
    watch.until_turns_ended(1).await;
    let turn = prompt("two").await.unwrap();
    second.send("a ".to_string()).unwrap();
    watch.until(|all| live_text(all).ends_with("a ")).await;

    proxy.cut();
    client.until_down().await;
    // New calls fail at once.
    let calls = async { is_transport(client.agent.list_agents().await) };
    let calls = tokio::time::timeout(Duration::from_millis(100), calls).await;
    assert!(calls.unwrap());
    // The server goes on: this turn ends, and the reply of the next one has begun.
    second.send("b".to_string()).unwrap();
    drop(second);
    app.ended(&session, &turn).await;
    let turn = app.prompt(&session, "three").await;
    third.send("c ".to_string()).unwrap();
    app.streaming(&session).await;

    proxy.restore();
    client.until_up().await;
    // The snapshot has what came before the connection.
    watch.until(|all| live_text(all) == "c ").await;
    third.send("d".to_string()).unwrap();
    watch.until(|all| live_text(all) == "c d").await;
    drop(third);
    app.ended(&session, &turn).await;
    watch.until_turns_ended(3).await;
    assert_eq!(watch.durable(), log(&app, &session).await);

    let changes = client.changes.lock().unwrap().clone();
    let last: Vec<_> = changes.iter().rev().take(2).rev().collect();
    assert!(
        matches!(
            last[..],
            [LinkState::Reconnecting { .. }, LinkState::Connected]
        ),
        "{changes:?}"
    );
    client.runtime.shutdown().await;
    app.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn answers_that_are_lost() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([Step::Reply(vec![text("hi")])]);
    let addr = free_addr();
    let server = || rpc_server(dir.path(), addr, "agent.service");
    let app = app(dir.path(), llm, server()).await;
    let proxy = Proxy::start(addr).await;
    let client = Client::start(dir.path(), proxy.addr).await;
    let mut sessions = client.agent.watch_sessions().await.unwrap();
    assert_eq!(
        soon(sessions.next()).await,
        Some(SessionListItem::SnapshotEnd)
    );

    // The server does the work, but its answer does not arrive.
    proxy.is_deaf.store(true, Ordering::SeqCst);
    let create = || client.agent.create_session(opts(), key("s"));
    let (answer, session) = tokio::join!(create(), async {
        let session = soon(async {
            loop {
                let page = app.agent.list_sessions(None, 10).await.unwrap();
                match page.sessions.first() {
                    Some(session) => return session.id.clone(),
                    None => tokio::time::sleep(Duration::from_millis(5)).await,
                }
            }
        })
        .await;
        proxy.cut();
        session
    });
    assert!(is_transport(answer));
    client.until_down().await;
    proxy.restore();
    client.until_up().await;
    assert_eq!(create().await.unwrap(), session);

    // The list begins again with a whole snapshot.
    assert!(matches!(
        soon(sessions.next()).await,
        Some(SessionListItem::Session(info)) if info.id == session
    ));

    proxy.is_deaf.store(true, Ordering::SeqCst);
    let prompt = || {
        client
            .agent
            .prompt_now(session.clone(), input("p"), key("p"))
    };
    let (answer, ()) = tokio::join!(prompt(), async {
        until(|| !app.llm.requests.lock().unwrap().is_empty()).await;
        proxy.cut();
    });
    assert!(is_transport(answer));
    client.until_down().await;
    proxy.restore();
    client.until_up().await;
    let turn = prompt().await.unwrap();
    app.ended(&session, &turn).await;

    // The same after a restart of the server.
    app.stop().await;
    client.until_down().await;
    let app = common::app(dir.path(), FakeLlm::default(), server()).await;
    client.until_up().await;
    assert_eq!(create().await.unwrap(), session);
    assert_eq!(prompt().await.unwrap(), turn);
    let other = client
        .agent
        .prompt_now(session.clone(), input("other"), key("p"));
    assert_eq!(other.await, Err(AgentError::KeyConflict));
    let log = log(&app, &session).await;
    let started = log
        .iter()
        .filter(|(_, event)| matches!(event, SessionEvent::TurnStarted { .. }));
    assert_eq!(started.count(), 1);
    let page = client.agent.list_sessions(None, 10).await.unwrap();
    assert_eq!(page.sessions.len(), 1);
    client.runtime.shutdown().await;
    app.stop().await;
}

fn copy(from: &Path, to: &Path) {
    let _ = std::fs::remove_dir_all(to);
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        match entry.file_type().unwrap().is_dir() {
            true => copy(&entry.path(), &target),
            false => drop(std::fs::copy(entry.path(), target).unwrap()),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_knows_less_than_before() {
    let dir = tempfile::tempdir().unwrap();
    let addr = free_addr();
    let start = |llm| {
        app(
            dir.path(),
            llm,
            rpc_server(dir.path(), addr, "agent.service"),
        )
    };
    let (data, backup) = (dir.path().join("mh"), dir.path().join("backup"));
    let app = start(FakeLlm::default()).await;
    let session = app.session("s").await;
    app.stop().await;
    copy(&data, &backup);

    let llm = FakeLlm::default();
    llm.push([Step::Reply(vec![text("lost")])]);
    let app = start(llm).await;
    let client = Client::start(dir.path(), addr).await;
    let watch = client.watch(&session).await;
    app.prompt(&session, "p").await;
    watch.until_turns_ended(1).await;
    app.stop().await;
    client.until_down().await;
    let before = watch.0.lock().unwrap().len();

    copy(&backup, &data);
    let app = start(FakeLlm::default()).await;
    watch.until(|all| all.len() >= before + 3).await;
    let items = watch.0.lock().unwrap().clone();
    assert!(
        matches!(
            &items[before..],
            [
                SessionItem::Reset,
                SessionItem::Durable { seq: 1, .. },
                SessionItem::Snapshot(None)
            ]
        ),
        "{:?}",
        &items[before..]
    );
    client.runtime.shutdown().await;
    app.stop().await;
}

/// The subscription waits for the network, and nothing is lost by that.
#[tokio::test(flavor = "multi_thread")]
async fn a_fast_reply() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let (parts, step) = mpsc::unbounded_channel();
    llm.push([Step::Slow(step)]);
    let addr = free_addr();
    let server = rpc_server(dir.path(), addr, "agent.service");
    let app = app(dir.path(), llm, server).await;
    let client = Client::start(dir.path(), addr).await;
    let session = app.session("s").await;
    let watch = client.watch(&session).await;
    app.prompt(&session, "p").await;
    let mut whole = String::new();
    for i in 0..20_000 {
        let part = format!("{i} ");
        whole.push_str(&part);
        parts.send(part).unwrap();
        if i % 500 == 0 {
            client.agent.list_agents().await.unwrap();
        }
    }
    watch.until(|all| live_text(all) == whole).await;
    drop(parts);
    watch.until_turns_ended(1).await;
    client.runtime.shutdown().await;
    app.stop().await;
}

type Socket = WebSocketStream<TcpStream>;

/// A client without the plugin. Returns the socket and the names of the Services.
async fn by_hand(addr: SocketAddr, token: &str, version: &str) -> Result<(Socket, String), Error> {
    let url = format!("ws://{addr}").parse().unwrap();
    let request = ClientRequestBuilder::new(url)
        .with_header("Authorization", format!("Bearer {token}"))
        .with_header(VERSION_HEADER, version);
    let socket = TcpStream::connect(addr).await.unwrap();
    let (socket, response) = client_async(request, socket).await?;
    let services = response.headers()[SERVICES_HEADER].to_str().unwrap();
    Ok((socket, services.to_string()))
}

async fn ask(socket: &mut Socket, request: Value) -> Value {
    let sent = socket.send(Message::text(request.to_string()));
    sent.await.unwrap();
    let answer = soon(socket.next()).await.unwrap().unwrap();
    serde_json::from_str(answer.to_text().unwrap()).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_protocol_by_hand() {
    let dir = tempfile::tempdir().unwrap();
    let addr = free_addr();
    let server = rpc_server(dir.path(), addr, "agent.service");
    let app = app(dir.path(), FakeLlm::default(), server).await;

    let refusal = |result: Result<_, Error>| match result {
        Err(Error::Http(refusal)) => {
            let version = refusal.headers()[VERSION_HEADER].to_str().unwrap();
            assert_eq!(version, VERSION);
            refusal.status().as_u16()
        }
        Err(other) => panic!("{other}"),
        Ok(_) => panic!("the server accepted it"),
    };
    assert_eq!(refusal(by_hand(addr, "wrong", VERSION).await), 401);
    assert_eq!(refusal(by_hand(addr, TOKEN, "0").await), 426);

    let (mut socket, services) = by_hand(addr, TOKEN, VERSION).await.unwrap();
    assert_eq!(services, "agent.service");
    let answer = ask(
        &mut socket,
        json!({"id": 1, "method": "agent.service.list_models"}),
    );
    assert_eq!(answer.await, json!({"id": 1, "result": []}));
    for (method, params, code) in [
        ("auth.service.host_id", json!({}), "not_exported"),
        ("no", json!({}), "not_exported"),
        ("agent.service.no", json!({}), "unknown_method"),
        ("agent.service.cancel", json!({}), "invalid_params"),
        (
            "agent.service.subscribe",
            json!({"session": "x"}),
            "not_found",
        ),
        (
            "agent.service.cancel",
            json!({"turn": "x".repeat(MAX_MESSAGE)}),
            "too_large",
        ),
    ] {
        let request = json!({"id": 7, "method": method, "params": params});
        let answer = ask(&mut socket, request).await;
        assert_eq!(
            (&answer["id"], &answer["error"]["code"]),
            (&json!(7), &json!(code))
        );
    }

    // A subscription, and the end of it.
    let request = json!({"id": 8, "method": "agent.service.watch_sessions"});
    let sub = ask(&mut socket, request).await["result"]["sub"].clone();
    let snapshot = soon(socket.next()).await.unwrap().unwrap();
    let snapshot: Value = serde_json::from_str(snapshot.to_text().unwrap()).unwrap();
    assert_eq!(snapshot, json!({"sub": sub, "event": "snapshot_end"}));
    let request = json!({"id": 9, "method": "rpc.unsubscribe", "params": {"sub": sub}});
    assert_eq!(ask(&mut socket, request).await["id"], 9);
    app.session("s").await;
    let request = json!({"id": 10, "method": "agent.service.list_agents"});
    assert_eq!(ask(&mut socket, request).await["id"], 10);
    app.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_service_that_is_not_exported() {
    let dir = tempfile::tempdir().unwrap();
    let addr = free_addr();
    let server = rpc_server(dir.path(), addr, "agent.service");
    let app = app(dir.path(), FakeLlm::default(), server).await;
    let client = Client::start(dir.path(), addr).await;
    let error = client.auth.host_id().await.unwrap_err();
    assert_eq!(error, AuthError::NotExported("auth.service".into()));
    client.agent.list_agents().await.unwrap();
    client.runtime.shutdown().await;
    app.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_with_another_version() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let tries = count.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            tries.fetch_add(1, Ordering::SeqCst);
            let _ = socket.read(&mut [0; 4096]).await;
            let answer =
                format!("HTTP/1.1 426 X\r\n{VERSION_HEADER}: 99\r\ncontent-length: 0\r\n\r\n");
            socket.write_all(answer.as_bytes()).await.unwrap();
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let client = Client::start(dir.path(), addr).await;
    let error = client.agent.list_agents().await.unwrap_err();
    assert!(error.to_string().contains("version 99"), "{error}");
    // Longer than the wait before a second try.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(count.load(Ordering::SeqCst), 1);
    client.runtime.shutdown().await;
}

/// The sessions of the list, for a subscriber that only adds and removes.
fn listed(items: &[SessionListItem]) -> Vec<SessionId> {
    let mut now = Vec::new();
    for item in items {
        match item {
            SessionListItem::Session(info) if !now.contains(&info.id) => now.push(info.id.clone()),
            SessionListItem::Session(_) | SessionListItem::SnapshotEnd => {}
            SessionListItem::Removed(id) => now.retain(|other| other != id),
        }
    }
    now
}

#[tokio::test(flavor = "multi_thread")]
async fn a_switch_to_another_server() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let (slow, parts) = mpsc::unbounded_channel();
    llm.push([Step::Slow(parts)]);
    let home = free_addr();
    let here = app(
        dir.path(),
        llm,
        rpc_server(dir.path(), home, "agent.service"),
    )
    .await;
    let other = dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    let llm = FakeLlm::default();
    llm.push([Step::Reply(vec![text("from far")])]);
    let far = free_addr();
    let there = app(&other, llm, rpc_server(&other, far, "agent.service")).await;
    let client = Client::start(dir.path(), home).await;
    let agent = &client.agent;

    // The list of the sessions, as it arrives.
    let mut list = agent.watch_sessions().await.unwrap();
    let items: Arc<Mutex<Vec<SessionListItem>>> = Arc::default();
    let (seen, happened) = (items.clone(), client.order.clone());
    tokio::spawn(async move {
        while let Some(item) = list.next().await {
            seen.lock().unwrap().push(item);
            happened.lock().unwrap().push("list".to_string());
        }
    });
    let shown = || listed(&items.lock().unwrap());

    // A turn runs on the first server.
    let first = agent.create_session(opts(), key("a")).await.unwrap();
    let watch = client.watch(&first).await;
    let mut events = agent.subscribe(first.clone(), None).await.unwrap();
    let turn = agent
        .prompt_now(first.clone(), input("one"), key("one"))
        .await
        .unwrap();
    slow.send("a ".to_string()).unwrap();
    watch.until(|all| live_text(all) == "a ").await;
    until(|| shown() == [first.clone()]).await;

    // The user adds a second server. Its token is another file.
    let office = ConnectionName::new("office");
    let connection = Connection {
        name: office.clone(),
        url: format!("ws://{far}"),
        token_file: "office.token".into(),
    };
    client.connections.add(connection).unwrap();
    let no_token = client.connections.switch(office.clone()).await;
    assert!(
        matches!(no_token, Err(ConnectionsError::Invalid(_))),
        "{no_token:?}"
    );
    agent
        .list_agents()
        .await
        .expect("the connection of before stays");
    std::fs::write(client.config.join("office.token"), TOKEN).unwrap();
    let mut current = client.connections.current();
    assert!(current.borrow_and_update().is_default());

    let before = client.order.lock().unwrap().len();
    client.connections.switch(office.clone()).await.unwrap();
    assert_eq!(*current.borrow_and_update(), office);
    client.until_at("office", before).await;
    // The list is the one of the other server, which has no session yet.
    until(|| shown().is_empty()).await;
    assert!(
        agent
            .list_sessions(None, 10)
            .await
            .unwrap()
            .sessions
            .is_empty()
    );
    // The subscription to the session of the server of before ends.
    soon(async { while events.next().await.is_some() {} }).await;
    let unknown = agent.subscribe(first.clone(), None).await.err();
    assert!(
        matches!(unknown, Some(AgentError::NotFound(_))),
        "{unknown:?}"
    );
    // Everybody heard of the switch before something of the new server arrived.
    let order = client.order.lock().unwrap()[before..].to_vec();
    assert_eq!(order[..2], ["office down", "office up"], "{order:?}");

    // The other server works, and the turn on the first one goes on meanwhile.
    let second = agent.create_session(opts(), key("b")).await.unwrap();
    let far_turn = agent
        .prompt_now(second.clone(), input("two"), key("two"))
        .await
        .unwrap();
    there.ended(&second, &far_turn).await;
    until(|| shown() == [second.clone()]).await;
    slow.send("b".to_string()).unwrap();
    drop(slow);
    here.ended(&first, &turn).await;

    // Back on the first server: the conversation is whole, and nothing is there two
    // times.
    let before = client.order.lock().unwrap().len();
    client
        .connections
        .switch(ConnectionName::default())
        .await
        .unwrap();
    client.until_at("default", before).await;
    until(|| shown() == [first.clone()]).await;
    let back = client.watch(&first).await;
    back.until_turns_ended(1).await;
    assert_eq!(back.durable(), log(&here, &first).await);
    let reply = back
        .durable()
        .into_iter()
        .find_map(|(_, event)| match event {
            SessionEvent::AssistantMessage { content, .. } => Some(format!("{content:?}")),
            _ => None,
        });
    assert!(reply.is_some_and(|reply| reply.contains("a b")));
    assert_eq!(
        log(&there, &second).await.len(),
        there.log(&second).await.len()
    );

    client.runtime.shutdown().await;
    here.stop().await;
    there.stop().await;
}

/// The search goes through the connection, page by page.
#[tokio::test(flavor = "multi_thread")]
async fn a_search_from_far() {
    use contract_agent::{SearchHit, Speaker};
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    llm.push([Step::Reply(vec![text("A heron stands in the water.")])]);
    let addr = free_addr();
    let app = app(
        dir.path(),
        llm,
        rpc_server(dir.path(), addr, "agent.service"),
    )
    .await;
    let client = Client::start(dir.path(), addr).await;

    let session = client.agent.create_session(opts(), key("s")).await.unwrap();
    let turn = client
        .agent
        .prompt_now(session.clone(), input("Where is the heron?"), key("one"))
        .await
        .unwrap();
    app.ended(&session, &turn).await;
    let first = client.agent.search("heron".into(), None, 1).await.unwrap();
    let by = |hits: &[SearchHit]| hits.iter().map(|hit| hit.by).collect::<Vec<_>>();
    assert_eq!(by(&first.hits), [Speaker::Model]);
    assert_eq!(first.hits[0].snippet, "A heron stands in the water.");
    let second = client.agent.search("heron".into(), first.next, 1);
    let second = second.await.unwrap();
    assert_eq!(by(&second.hits), [Speaker::User]);
    assert_eq!(
        (second.hits[0].session.clone(), second.next),
        (session, None)
    );
    let long = "a".repeat(contract_agent::MAX_SEARCH_BYTES + 1);
    let refused = client.agent.search(long, None, 1).await;
    assert_eq!(refused, Err(AgentError::TooLarge));
    client.runtime.shutdown().await;
    app.stop().await;
}

/// The roles of the server are saved, listed and removed through the connection.
#[tokio::test(flavor = "multi_thread")]
async fn roles_from_far() {
    use contract_agent::{AgentId, RoleInfo};
    let dir = tempfile::tempdir().unwrap();
    let addr = free_addr();
    let app = app(
        dir.path(),
        FakeLlm::default(),
        rpc_server(dir.path(), addr, "agent.service"),
    )
    .await;
    let client = Client::start(dir.path(), addr).await;

    let listed = client.agent.list_roles().await.unwrap();
    assert!(listed.roles.is_empty());
    assert!(listed.problems.is_empty());
    assert!(listed.tools.iter().any(|tool| tool.name == "read_file"));
    let reviewer = RoleInfo {
        id: AgentId::new("reviewer"),
        description: "Reviews a change.".to_string(),
        model: Some("fake/reviewer".parse().unwrap()),
        tools: Some(vec!["read_file".to_string()]),
        prompt: "You review changes.".to_string(),
    };
    let id = reviewer.id.clone();
    client.agent.save_role(reviewer.clone()).await.unwrap();
    let file = dir.path().join("mh/config/agents/reviewer.md");
    assert!(file.exists());
    // The server's own list of agents has it too.
    let agents = app.agent.list_agents().await.unwrap();
    assert!(agents.iter().any(|info| info.id == id));
    let listed = client.agent.list_roles().await.unwrap();
    assert_eq!(listed.roles.len(), 1);
    assert_eq!(listed.roles[0], reviewer);
    let reserved = RoleInfo {
        id: AgentId::new("default"),
        ..reviewer
    };
    let refused = client.agent.save_role(reserved).await.unwrap_err();
    assert!(matches!(refused, AgentError::InvalidRole(_)), "{refused:?}");

    client.agent.delete_role(id).await.unwrap();
    assert!(!file.exists());
    assert!(client.agent.list_roles().await.unwrap().roles.is_empty());
    client.runtime.shutdown().await;
    app.stop().await;
}

/// A question of the agent is answered through the connection.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_from_far() {
    use contract_agent::{QuestionId, Reply};
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let ask = json!({"question": "Which one?", "options": [{"label": "a"}, {"label": "b"}]});
    llm.push([
        Step::Reply(vec![common::call("1", "ask_user", ask)]),
        Step::Reply(vec![text("Then b.")]),
    ]);
    let addr = free_addr();
    let mut server = rpc_server(dir.path(), addr, "agent.service");
    server.push(Arc::new(tool_ask::ToolAsk));
    let app = app(dir.path(), llm, server).await;
    let client = Client::start(dir.path(), addr).await;

    let session = client.agent.create_session(opts(), key("s")).await.unwrap();
    let watch = client.watch(&session).await;
    let turn = client
        .agent
        .prompt_now(session.clone(), input("Choose"), key("one"))
        .await
        .unwrap();
    let question = |all: &[SessionItem]| -> Option<QuestionId> {
        all.iter().find_map(|item| match item {
            SessionItem::Durable {
                event: SessionEvent::QuestionAsked { question, .. },
                ..
            } => Some(question.clone()),
            _ => None,
        })
    };
    watch.until(|all| question(all).is_some()).await;
    let asked = question(&watch.0.lock().unwrap()).unwrap();
    let answer = |reply: Reply| client.agent.answer(session.clone(), asked.clone(), reply);
    // The errors keep their kind on the way, with what they carry.
    let wrong = answer(Reply::Options(vec![5])).await;
    assert!(
        matches!(wrong, Err(AgentError::InvalidAnswer(_))),
        "{wrong:?}"
    );
    answer(Reply::Options(vec![1])).await.unwrap();
    answer(Reply::Options(vec![1])).await.unwrap();
    let late = answer(Reply::Text("c".into())).await;
    assert_eq!(
        late,
        Err(AgentError::AlreadyAnswered(Reply::Options(vec![1])))
    );
    app.ended(&session, &turn).await;
    watch.until_turns_ended(1).await;
    assert_eq!(watch.durable(), log(&app, &session).await);
    client.runtime.shutdown().await;
    app.stop().await;
}

fn openai() -> ProviderId {
    ProviderId::new("openai")
}

fn record(host: HostId, access: &str, left: u64) -> CredentialRecord {
    CredentialRecord {
        provider: openai(),
        host_id: host,
        client_id: "c".into(),
        subject: "s".into(),
        email: Some("a@b".into()),
        signed_in_at: now(),
        tokens: Tokens {
            access: Secret::new(access),
            refresh: Secret::new("refresh"),
            id: Secret::new("i"),
            expires_at: now() + left,
            refresh_at: None,
            scopes: vec![],
        },
    }
}

/// Gives every request the same answer, and keeps the requests.
async fn http(body: String) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut got = Vec::new();
            loop {
                assert!(socket.read_buf(&mut got).await.unwrap() > 0);
                let text = String::from_utf8_lossy(&got).to_lowercase();
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let length = head.split_once("content-length: ").unwrap().1;
                let length: usize = length.split("\r\n").next().unwrap().parse().unwrap();
                if body.len() >= length {
                    break;
                }
            }
            seen.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&got).into_owned());
            let answer = format!("HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n{body}");
            socket.write_all(answer.as_bytes()).await.unwrap();
        }
    });
    (url, requests)
}

#[tokio::test(flavor = "multi_thread")]
async fn credentials_of_a_server() {
    let dir = tempfile::tempdir().unwrap();
    let fresh = json!({"access_token": "new", "refresh_token": "next", "expires_in": 3600});
    let (url, refreshes) = http(fresh.to_string()).await;
    let endpoints = Endpoints {
        token: format!("{url}/token"),
        ..Endpoints::default()
    };
    let data = dir.path().join("data");
    let siwc = Siwc::with_endpoints(data.clone(), endpoints).unwrap();
    let addr = free_addr();
    let mut plugins = rpc_server(dir.path(), addr, "auth.service");
    plugins.push(Arc::new(AuthSiwc::new(data, siwc)));
    let cell = Arc::new(Mutex::new(None));
    let credentials = cell.clone();
    let manifest = Manifest::new("credentials").requires::<dyn Credentials>();
    plugins.push(plugin(manifest, move |ctx| {
        let cell = cell.clone();
        async move {
            *cell.lock().unwrap() = Some(ctx.require::<dyn Credentials>()?);
            Ok(())
        }
    }));
    let server = launch(Runtime::new(), plugins).await.unwrap();
    let credentials: Arc<dyn Credentials> = credentials.lock().unwrap().take().unwrap();
    let client = Client::start(dir.path(), addr).await;

    let other = HostId("another".into());
    let result = client.auth.import(record(other.clone(), "old", 1)).await;
    assert_eq!(result.unwrap_err(), AuthError::WrongHost(other));
    assert!(client.auth.status(openai()).await.unwrap().is_none());

    // The server refreshes the token by itself, and the same record again changes nothing.
    let host = client.auth.host_id().await.unwrap();
    let record = record(host, "old", 1);
    for _ in 0..2 {
        let account = client.auth.import(record.clone()).await.unwrap();
        assert_eq!(account.email.as_deref(), Some("a@b"));
        let token = credentials.access_token(openai()).await.unwrap();
        assert_eq!(token.expose(), "new");
    }
    assert_eq!(refreshes.lock().unwrap().len(), 1);
    client.runtime.shutdown().await;
    drop(credentials);
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn imported_credentials_are_used() {
    let item = json!({"type": "message", "content": [{"type": "output_text", "text": "hi"}]});
    let events = [
        json!({"type": "response.output_item.done", "output_index": 0, "item": item}),
        json!({"type": "response.completed", "response": {"usage": {}}}),
    ];
    let events = events.iter().map(|event| format!("data: {event}\n\n"));
    let (url, requests) = http(events.collect()).await;
    let dir = tempfile::tempdir().unwrap();
    let addr = free_addr();
    let profile = format!(
        "[profile]\nextends = \"server\"\n[plugin.rpc-server]\nbind = \"{addr}\"\n\
         [plugin.llm-core]\nproviders = [\"openai\"]\ndefault_model = \"openai/m\"\n\
         [plugin.llm-core.auth]\nopenai = \"siwc\"\n\
         [plugin.llm-core.provider.openai]\nbase_url = {{ openai-responses = \"{url}\" }}\n"
    );
    let server = launch(
        Runtime::new(),
        plugins(&dir.path().join("server"), &profile),
    )
    .await;
    let server = server.unwrap();
    let client = Client::start(dir.path(), addr).await;

    let host = client.auth.host_id().await.unwrap();
    let account = client.auth.import(record(host, "of-the-plan", 3000)).await;
    assert!(!account.unwrap().signed_out);
    let session = client.agent.create_session(opts(), key("s")).await.unwrap();
    let watch = client.watch(&session).await;
    let prompt = client.agent.prompt_now(session, input("p"), key("p"));
    prompt.await.unwrap();
    watch.until_turns_ended(1).await;
    let has_reply = watch.durable().iter().any(|(_, event)| {
        let hi = text("hi");
        matches!(event, SessionEvent::AssistantMessage { content, .. } if content[..] == [hi])
    });
    assert!(has_reply);
    let request = requests.lock().unwrap()[0].to_lowercase();
    assert!(request.contains("authorization: bearer of-the-plan"));
    client.runtime.shutdown().await;
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_of_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let addr = free_addr();
    let count = Arc::new(AtomicUsize::new(0));
    let start = || async {
        let mut plugins = rpc_server(dir.path(), addr, "ui.feed");
        plugins.push(Arc::new(contrib_core::ContribCore));
        let count = count.clone();
        let manifest = Manifest::new("counter").requires::<dyn UiRegistry>();
        plugins.push(plugin(manifest, move |ctx| {
            let count = count.clone();
            async move {
                let registry = ctx.require::<dyn UiRegistry>()?;
                let item = |n: usize| {
                    DataContribution::StatusItem(StatusItem {
                        text: format!("count {n}"),
                        action: None,
                    })
                };
                let never = ctx.callback(|_: Action| async { Ok(None) });
                let shown = registry.add(&ctx, item(count.load(Ordering::SeqCst)), never)?;
                let changer = registry.clone();
                let on_action = ctx.callback(move |action: Action| {
                    let (count, registry, shown) = (count.clone(), changer.clone(), shown.clone());
                    async move {
                        if action.id == "fail" {
                            return Err("it cannot be done".to_string());
                        }
                        let n = count.fetch_add(1, Ordering::SeqCst) + 1;
                        registry.update(&shown, item(n)).unwrap();
                        Ok(Some(format!("now {n}")))
                    }
                });
                let command = Command {
                    name: None,
                    title: "Count".into(),
                    shortcut: None,
                    action: Action::new("count"),
                };
                registry.add(&ctx, DataContribution::Command(command), on_action)?;
                Ok(())
            }
        }));
        launch(Runtime::new(), plugins).await.unwrap()
    };
    let server = start().await;
    let proxy = Proxy::start(addr).await;
    let client = Client::start(dir.path(), proxy.addr).await;
    let mut feed = client.ui.subscribe().await.unwrap();
    let status = |all: &[contract_ui::Contribution]| match &all[0].item {
        DataContribution::StatusItem(item) => item.text.clone(),
        other => panic!("{other:?}"),
    };
    let all = soon(feed.next()).await.unwrap();
    assert_eq!((all.len(), status(&all)), (2, "count 0".to_string()));
    assert_eq!(all[1].plugin, "counter");
    let command = all[1].id.clone();
    let invoke = |id: &str| client.ui.invoke(command.clone(), Action::new(id));
    assert_eq!(invoke("count").await, Ok(Some("now 1".to_string())));
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert_eq!(status(&soon(feed.next()).await.unwrap()), "count 1");
    let error = UiError::Failed("it cannot be done".into());
    assert_eq!(invoke("fail").await, Err(error));

    // A change that the client could not see.
    proxy.cut();
    client.until_down().await;
    assert!(matches!(invoke("count").await, Err(UiError::Transport(_))));
    server.shutdown().await;
    count.store(5, Ordering::SeqCst);
    let server = start().await;
    proxy.restore();
    client.until_up().await;
    let all = soon(feed.next()).await.unwrap();
    assert_eq!((all.len(), status(&all)), (2, "count 5".to_string()));
    // The command of the server from before is another one.
    assert_eq!(invoke("count").await, Err(UiError::NotFound));
    let gone = server.disable("counter");
    gone.await.unwrap();
    assert!(
        soon(async {
            loop {
                if feed.next().await.unwrap().is_empty() {
                    return true;
                }
            }
        })
        .await
    );
    client.runtime.shutdown().await;
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_state_of_the_link_for_a_late_plugin() {
    let dir = tempfile::tempdir().unwrap();
    let addr = free_addr();
    let text = format!(
        "[profile]\nplugins = [\"rpc-client\"]\n[plugin.rpc-client]\nurl = \"ws://{addr}\"\n"
    );
    let mut plugins = plugins(&dir.path().join("client"), &text);
    let (send, mut answers) = mpsc::unbounded_channel();
    let manifest = Manifest::new("late").requires::<dyn AgentService>();
    plugins.push(plugin(manifest, move |ctx| {
        let answer = send.clone();
        async move {
            ctx.emit(LinkWatch { answer }).await;
            Ok(())
        }
    }));
    let client = launch(Runtime::new(), plugins).await.unwrap();
    let mut state = soon(answers.recv()).await.unwrap();
    let is_down = |link: &LinkChanged| matches!(link.state, LinkState::Reconnecting { .. });
    soon(state.wait_for(is_down)).await.unwrap();
    let server = rpc_server(dir.path(), addr, "agent.service");
    let app = app(dir.path(), FakeLlm::default(), server).await;
    soon(state.wait_for(|link| link.state == LinkState::Connected))
        .await
        .unwrap();
    client.shutdown().await;
    app.stop().await;
}

/// The calls of the second version of the protocol arrive, with what they return.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_session_can_do_from_far() {
    use contract_agent::{Answer, KeySource, Mode, Prompted, SessionState, TurnOutcome, WhenBusy};

    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let (parts, slow) = mpsc::unbounded_channel();
    llm.push([Step::Slow(slow), Step::Reply(vec![text("second")])]);
    let addr = free_addr();
    let server = rpc_server(dir.path(), addr, "agent.service");
    let app = app(dir.path(), llm.clone(), server).await;
    let client = Client::start(dir.path(), addr).await;
    let agent = &client.agent;

    let session = agent.create_session(opts(), key("s")).await.unwrap();
    let mut list = agent.watch_sessions().await.unwrap();
    while soon(list.next()).await != Some(SessionListItem::SnapshotEnd) {}
    let first = agent.prompt(session.clone(), input("one"), key("one"), WhenBusy::Queue);
    let Ok(Prompted::Turn(first)) = first.await else {
        panic!("no turn started");
    };
    parts.send("x".to_string()).unwrap();
    app.streaming(&session).await;

    // An input waits, and the one that the user takes back does not come again.
    let queue =
        |name: &'static str, busy| agent.prompt(session.clone(), input(name), key(name), busy);
    let Ok(Prompted::Queued(two)) = queue("two", WhenBusy::Queue).await else {
        panic!("the input did not wait");
    };
    let Ok(Prompted::Queued(three)) = queue("three", WhenBusy::Steer).await else {
        panic!("the input did not wait");
    };
    assert_ne!(two, three);
    assert_eq!(
        queue("four", WhenBusy::Reject).await,
        Err(AgentError::SessionBusy)
    );
    agent.unqueue(session.clone(), three).await.unwrap();
    assert_eq!(
        queue("three", WhenBusy::Steer).await,
        Err(AgentError::Unqueued)
    );

    agent
        .rename_session(session.clone(), Some("A name".into()))
        .await
        .unwrap();
    let too_long = agent.rename_session(session.clone(), Some("x".repeat(300)));
    assert!(matches!(too_long.await, Err(AgentError::InvalidTitle(_))));
    agent.set_mode(session.clone(), Mode::Full).await.unwrap();
    agent.set_archived(session.clone(), true).await.unwrap();
    assert_eq!(
        agent.delete_session(session.clone()).await,
        Err(AgentError::SessionBusy)
    );
    let listed = agent
        .list_sessions(None, 10)
        .await
        .unwrap()
        .sessions
        .remove(0);
    assert_eq!(listed.title, "A name");
    assert_eq!((listed.mode, listed.archived), (Mode::Full, true));
    assert_eq!(listed.state, SessionState::Running);

    drop(parts);
    assert_eq!(app.ended(&session, &first).await, TurnOutcome::Completed);
    let watch = client.watch(&session).await;
    watch.until_turns_ended(2).await;
    let wrong = Answer::Reject { note: None };
    let unknown = agent.respond(session.clone(), contract_agent::ApprovalId::new("?"), wrong);
    assert!(matches!(unknown.await, Err(AgentError::NotFound(_))));

    // A key goes through this connection, because it ends at the same machine.
    let fake = || ProviderId::new("fake");
    assert_eq!(
        agent.list_providers().await.unwrap()[0].key,
        KeySource::None
    );
    agent
        .set_api_key(fake(), Some(Secret::new("sk-far")))
        .await
        .unwrap();
    assert_eq!(
        agent.list_providers().await.unwrap()[0].key,
        KeySource::File
    );
    assert_eq!(
        llm.keys.lock().unwrap()[0],
        ("fake".to_string(), Some("sk-far".to_string()))
    );
    let refused = agent.set_api_key(ProviderId::new("other"), None).await;
    assert!(matches!(refused, Err(AgentError::Refused(_))));
    assert_eq!(agent.list_rules(None).await.unwrap(), []);
    agent
        .remove_rule(contract_agent::RuleId("none".into()))
        .await
        .unwrap();

    // The end of the session ends the subscription to it, and the list says so.
    agent.delete_session(session.clone()).await.unwrap();
    watch
        .until(|all| all.last() == Some(&SessionItem::Reset))
        .await;
    soon(async { while list.next().await != Some(SessionListItem::Removed(session.clone())) {} })
        .await;
    let gone = agent.subscribe(session.clone(), None).await;
    assert!(matches!(gone, Err(AgentError::NotFound(_))));
    agent.delete_session(session).await.unwrap();
    client.runtime.shutdown().await;
    app.stop().await;
}
