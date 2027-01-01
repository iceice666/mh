//! A phone behind the HTTPS proxy and a desktop talking to the same daemon.
mod common;

use std::fs;
use std::net::SocketAddr;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use common::remote::{Proxy, free_addr, plugins, rpc_server};
use common::{
    App, FakeLlm, PromptNow, Step, app, call, find, input, key, opts, plugin, soon, text,
};
use contract_agent::{
    AgentService, Answer, Reply, SessionEvent, SessionId, SessionItem, TurnOutcome,
};
use contract_remote::ServicesWatch;
use mh_core::{Manifest, Runtime};
use mh_profile::Paths;
use remote_web::auth::Devices;
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode as Status};
use serde_json::{Value, json};
use tokio::sync::mpsc;

const CREATE: &str = "00000000-0000-4000-8000-000000000001";
const FIRST: &str = "00000000-0000-4000-8000-000000000002";

fn create(cwd: &Path) -> Value {
    json!({"key":CREATE,"cwd":cwd,"agent":"default","mode":"ask"})
}

fn prompt() -> Value {
    json!({"key":FIRST,"text":"hello","busy":"reject"})
}

struct Phone {
    http: Client,
    addr: SocketAddr,
    cookie: String,
    root: PathBuf,
}

async fn start(dir: &Path, rpc: Option<SocketAddr>) -> (App, Phone, Devices) {
    let root = dir.join("work");
    fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let web = dir.join("web");
    let data = Paths::under(&web).data;
    fs::create_dir_all(&data).unwrap();
    let devices = Devices::new(&data).unwrap();
    let addr = free_addr();
    let config = format!(
        r#"
        [profile]
        plugins = ["remote-web"]
        [plugin.remote-web]
        bind = "{addr}"
        origin = "https://mh.test"
        roots = [{}]
    "#,
        json!(root)
    );
    let mut more = plugins(&web, &config);
    more.push(Arc::new(approval_default::ApprovalDefault));
    more.push(Arc::new(tool_ask::ToolAsk));
    if let Some(rpc) = rpc {
        more.extend(rpc_server(dir, rpc, "agent.service"));
    }
    let server = app(dir, FakeLlm::default(), more).await;
    let phone = Phone {
        http: Client::builder().no_proxy().build().unwrap(),
        addr,
        root,
        cookie: String::new(),
    };
    (server, phone, devices)
}

async fn paired(dir: &Path, rpc: Option<SocketAddr>) -> (App, Phone) {
    let (server, mut phone, devices) = start(dir, rpc).await;
    let challenge = phone.claim(&devices.pair().unwrap()).await;
    devices.confirm(&challenge).unwrap();
    (server, phone)
}

async fn expect(request: RequestBuilder, status: Status) -> Response {
    let response = soon(request.send()).await.unwrap();
    assert_eq!(response.status(), status, "{}", response.url());
    response
}

async fn ok(request: RequestBuilder) -> Value {
    expect(request, Status::OK).await.json().await.unwrap()
}

impl Phone {
    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let url = format!("http://{}/api/v1/{path}", self.addr);
        let mut request = self
            .http
            .request(method, url)
            .header("host", "mh.test")
            .header("x-forwarded-proto", "https");
        if !self.cookie.is_empty() {
            request = request.header("cookie", &self.cookie);
        }
        request
    }

    fn get(&self, path: &str) -> RequestBuilder {
        self.request(Method::GET, path)
    }

    fn post(&self, path: &str, body: Value) -> RequestBuilder {
        self.request(Method::POST, path)
            .header("origin", "https://mh.test")
            .header("x-mh-request", "1")
            .json(&body)
    }

    async fn claim(&mut self, code: &str) -> String {
        let response = expect(self.post("pair", json!({"code":code})), Status::OK).await;
        let cookie = response.headers()["set-cookie"].to_str().unwrap();
        assert!(cookie.starts_with("__Host-mh-device="));
        for attr in ["Path=/", "Secure", "HttpOnly", "SameSite=Strict"] {
            assert!(cookie.split("; ").any(|part| part == attr));
        }
        self.cookie = cookie.split(';').next().unwrap().into();
        let body: Value = response.json().await.unwrap();
        body["challenge"].as_str().unwrap().into()
    }

    async fn events(&self, path: &str) -> Events {
        let response = expect(self.get(path), Status::OK).await;
        assert_eq!(response.headers()["content-type"], "text/event-stream");
        Events {
            response,
            buffer: Vec::new(),
        }
    }
}

struct Events {
    response: Response,
    buffer: Vec<u8>,
}

impl Events {
    // Neither UTF-8 characters nor SSE records need line up with HTTP chunks.
    async fn read(&mut self) -> Option<Value> {
        loop {
            if let Some(end) = self.buffer.windows(2).position(|w| w == b"\n\n") {
                let frame: Vec<_> = self.buffer.drain(..end + 2).collect();
                let event: Value =
                    serde_json::from_slice(frame.strip_prefix(b"data:").unwrap()).unwrap();
                if event["kind"] != "ping" {
                    return Some(event);
                }
            } else if let Some(chunk) = self.response.chunk().await.unwrap() {
                self.buffer.extend_from_slice(&chunk);
            } else {
                assert!(self.buffer.is_empty());
                return None;
            }
        }
    }

    async fn next(&mut self) -> Value {
        soon(self.read()).await.expect("open SSE stream")
    }

    async fn until(&mut self, kind: &str) -> Value {
        soon(async {
            loop {
                let event = self.next().await;
                if event["kind"] == kind {
                    return event;
                }
                assert_ne!(event["kind"], "ended", "expected {kind}, got {event}");
            }
        })
        .await
    }
}

#[tokio::test]
async fn pairing_requires_desktop_confirmation_and_revocation_closes_both_streams() {
    let dir = tempfile::tempdir().unwrap();
    let (a, mut phone, devices) = start(dir.path(), None).await;
    let id = a.session("s").await;
    let path = format!("sessions/{id}/events");
    expect(phone.get("sessions"), Status::UNAUTHORIZED).await;
    let code = devices.pair().unwrap();
    let challenge = phone.claim(&code).await;
    expect(phone.post("pair", json!({"code":code})), Status::FORBIDDEN).await;
    expect(phone.get(&path), Status::UNAUTHORIZED).await;
    let device = devices.confirm(&challenge).unwrap();
    let mut inbox = phone.events("events").await;
    assert_eq!(inbox.next().await["sessions"][0]["id"], json!(id));
    let mut chat = phone.events(&path).await;
    chat.until("ready").await;
    devices.revoke(&device).unwrap();
    expect(phone.get(&path), Status::UNAUTHORIZED).await;
    expect(
        phone.post("sessions", create(&phone.root)),
        Status::UNAUTHORIZED,
    )
    .await;
    assert_eq!(soon(inbox.read()).await, None);
    assert_eq!(soon(chat.read()).await, None);
    a.stop().await;
}

#[tokio::test]
async fn a_valid_cookie_does_not_bypass_proxy_and_csrf_checks() {
    let dir = tempfile::tempdir().unwrap();
    let (a, phone) = paired(dir.path(), None).await;
    for (name, value) in [
        ("host", "wrong.test"),
        ("x-forwarded-proto", "http"),
        ("origin", "https://wrong.test"),
        ("origin", ""),
        ("x-mh-request", ""),
    ] {
        let mut req = phone.post("sessions", create(&phone.root)).build().unwrap();
        if value.is_empty() {
            req.headers_mut().remove(name);
        } else {
            req.headers_mut().insert(name, value.parse().unwrap());
        }
        let response = soon(phone.http.execute(req)).await.unwrap();
        assert_eq!(response.status(), Status::FORBIDDEN, "{name}: {value}");
    }
    expect(
        phone.get("events").header("origin", "https://wrong.test"),
        Status::FORBIDDEN,
    )
    .await;
    assert_eq!(ok(phone.get("sessions")).await, json!([]));
    ok(phone.post("sessions", create(&phone.root))).await;
    a.stop().await;
}

#[tokio::test]
async fn knowing_an_id_or_following_a_link_does_not_grant_access() {
    let dir = tempfile::tempdir().unwrap();
    let (a, phone) = paired(dir.path(), None).await;
    let outside = dir.path().join("private");
    fs::create_dir(&outside).unwrap();
    let escape = phone.root.join("shortcut");
    symlink(&outside, &escape).unwrap();
    for path in [&outside, &escape] {
        expect(phone.post("sessions", create(path)), Status::NOT_FOUND).await;
        expect(
            phone.get("projects").query(&[("path", path)]),
            Status::NOT_FOUND,
        )
        .await;
    }
    let listing = ok(phone.get("projects").query(&[("path", &phone.root)])).await;
    assert_eq!(listing["directories"], json!([]));
    let mut options = opts();
    options.cwd = Some(outside);
    let hidden = a
        .agent
        .create_session(options, key("private"))
        .await
        .unwrap();
    let base = format!("sessions/{hidden}");
    expect(phone.get(&base), Status::NOT_FOUND).await;
    expect(phone.get(&format!("{base}/events")), Status::NOT_FOUND).await;
    expect(
        phone.post(&format!("{base}/prompt"), prompt()),
        Status::NOT_FOUND,
    )
    .await;
    assert_eq!(ok(phone.get("sessions")).await, json!([]));
    let mut inbox = phone.events("events").await;
    assert_eq!(inbox.next().await, json!({"kind":"snapshot","sessions":[]}));
    let visible = a.session("public").await;
    assert_eq!(inbox.next().await["session"]["id"], json!(visible));
    a.stop().await;
}

#[tokio::test]
async fn an_open_chat_must_not_leak_the_next_delta_after_symlink_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let (a, phone) = paired(dir.path(), None).await;
    let cwd = phone.root.join("project");
    fs::create_dir(&cwd).unwrap();
    let created = ok(phone.post("sessions", create(&cwd))).await;
    let id: SessionId = serde_json::from_value(created["id"].clone()).unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    a.llm.push([Step::Slow(rx)]);
    let turn = a.prompt(&id, "go").await;
    let mut stream = phone.events(&format!("sessions/{id}/events")).await;
    stream.until("ready").await;
    tx.send("public".into()).unwrap();
    assert_eq!(stream.until("delta").await["text"], "public");
    fs::rename(&cwd, dir.path().join("moved")).unwrap();
    symlink(dir.path().join("moved"), &cwd).unwrap();
    expect(phone.get(&format!("sessions/{id}")), Status::NOT_FOUND).await;
    tx.send("private".into()).unwrap();
    let next = soon(stream.read()).await;
    drop(tx);
    a.ended(&id, &turn).await;
    a.stop().await;
    assert_eq!(next, None);
}

// Deliver a request, but cut the connection once an independent stream proves
// the operation committed. The retry must not need anything from the response.
async fn lose_response(
    phone: &Phone,
    path: &str,
    body: Value,
    stream: &mut Events,
    kind: &str,
) -> Value {
    let proxy = Proxy::start(phone.addr).await;
    proxy.is_deaf.store(true, Ordering::SeqCst);
    let mut request = phone.post(path, body).build().unwrap();
    request.url_mut().set_port(Some(proxy.addr.port())).unwrap();
    let pending = phone.http.execute(request);
    tokio::pin!(pending);
    let event = tokio::select! {
        result = &mut pending => panic!("expected no response, got {result:?}"),
        event = stream.until(kind) => event,
    };
    proxy.cut();
    assert!(soon(pending).await.is_err());
    event
}

#[tokio::test]
async fn separate_create_and_first_prompt_keys_survive_two_lost_responses() {
    let dir = tempfile::tempdir().unwrap();
    let (a, phone) = paired(dir.path(), None).await;
    a.llm.push([Step::Reply(vec![text("once")])]);
    let mut inbox = phone.events("events").await;
    assert_eq!(inbox.next().await["sessions"], json!([]));
    let row = lose_response(
        &phone,
        "sessions",
        create(&phone.root),
        &mut inbox,
        "session",
    )
    .await;
    let created = ok(phone.post("sessions", create(&phone.root))).await;
    assert_eq!(created["id"], row["session"]["id"]);
    let id: SessionId = serde_json::from_value(created["id"].clone()).unwrap();
    let path = format!("sessions/{id}/prompt");
    let mut chat = phone.events(&format!("sessions/{id}/events")).await;
    chat.until("ready").await;
    let ended = lose_response(&phone, &path, prompt(), &mut chat, "ended").await;
    assert_eq!(ended["outcome"], "completed");
    assert_eq!(ok(phone.post(&path, prompt())).await["turn"], ended["turn"]);
    let mut changed = prompt();
    changed["text"] = json!("different");
    expect(phone.post(&path, changed), Status::CONFLICT).await;
    assert_eq!(ok(phone.get("sessions")).await.as_array().unwrap().len(), 1);
    assert_eq!(a.llm.requests.lock().unwrap().len(), 1);
    let log = a.log(&id).await;
    assert_eq!(
        log.iter()
            .filter(|e| matches!(e, SessionEvent::UserMessage { .. }))
            .count(),
        1
    );
    a.stop().await;
}

async fn replay(events: &mut Events, mut seq: u64) -> Vec<Value> {
    let mut history = Vec::new();
    loop {
        let event = events.next().await;
        if event["kind"] == "ready" {
            return history;
        }
        seq += 1;
        assert_eq!(event["seq"], seq, "{event}");
        history.push(event);
    }
}

#[tokio::test]
async fn resume_is_exclusive_and_cursor_ahead_resets_before_full_replay() {
    let dir = tempfile::tempdir().unwrap();
    let (a, phone) = paired(dir.path(), None).await;
    let id = a.session("s").await;
    let path = format!("sessions/{id}/events");
    let (tx, rx) = mpsc::unbounded_channel();
    a.llm.push([Step::Slow(rx)]);
    let mut live = phone.events(&path).await;
    let mut all = replay(&mut live, 0).await;
    let turn = a.prompt(&id, "go").await;
    loop {
        let event = live.next().await;
        assert_eq!(event["seq"], all.len() + 1);
        all.push(event);
        if all.last().unwrap()["kind"] == "started" {
            break;
        }
    }
    tx.send("你好".into()).unwrap();
    assert_eq!(live.until("delta").await["text"], "你好");
    drop(live);
    let cursor = all.len() as u64;
    let resume = format!("{path}?after={cursor}");
    let mut resumed = phone.events(&resume).await;
    assert_eq!(resumed.next().await, json!({"kind":"ready","text":"你好"}));
    drop(resumed);
    drop(tx);
    assert_eq!(a.ended(&id, &turn).await, TurnOutcome::Completed);
    let tail = replay(&mut phone.events(&resume).await, cursor).await;
    assert!(
        tail.iter()
            .any(|e| e["kind"] == "assistant" && e["text"] == "你好")
    );
    assert!(
        tail.iter()
            .any(|e| e["kind"] == "ended" && e["turn"] == json!(turn))
    );
    all.extend(tail);
    let mut ahead = phone.events(&format!("{path}?after=999999")).await;
    assert_eq!(ahead.next().await, json!({"kind":"reset"}));
    assert_eq!(replay(&mut ahead, 0).await, all);
    a.stop().await;
}

async fn desktop(dir: &Path, addr: SocketAddr) -> (Runtime, Arc<dyn AgentService>) {
    let config = format!(
        r#"
        [profile]
        plugins = ["rpc-client"]
        [plugin.rpc-client]
        url = "ws://{addr}"
    "#
    );
    let mut client = plugins(&dir.join("client"), &config);
    let (send, mut recv) = mpsc::unbounded_channel();
    let manifest = Manifest::new("probe").requires::<dyn AgentService>();
    client.push(plugin(manifest, move |ctx| {
        let send = send.clone();
        async move {
            let (answer, mut answers) = mpsc::unbounded_channel();
            ctx.emit(ServicesWatch { answer }).await;
            send.send((ctx.require::<dyn AgentService>()?, answers.try_recv()?))
                .unwrap();
            Ok(())
        }
    }));
    let runtime = mh_cli::launch(Runtime::new(), client).await.unwrap();
    let (agent, mut services) = recv.try_recv().unwrap();
    soon(services.wait_for(|names| names.iter().any(|s| s == "agent.service")))
        .await
        .unwrap();
    (runtime, agent)
}

#[tokio::test]
async fn rpc_turn_in_a_phone_session_survives_closing_the_desktop() {
    let dir = tempfile::tempdir().unwrap();
    let addr = free_addr();
    let (a, phone) = paired(dir.path(), Some(addr)).await;
    let (runtime, agent) = desktop(dir.path(), addr).await;
    let created = ok(phone.post("sessions", create(&phone.root))).await;
    let id: SessionId = serde_json::from_value(created["id"].clone()).unwrap();
    let page = agent.list_sessions(None, 10).await.unwrap();
    assert_eq!(page.sessions[0].id, id);
    let mut rpc = agent.subscribe(id.clone(), None).await.unwrap();
    let mut chat = phone.events(&format!("sessions/{id}/events")).await;
    chat.until("ready").await;
    let (tx, rx) = mpsc::unbounded_channel();
    a.llm.push([Step::Slow(rx)]);
    let turn = agent
        .prompt_now(id.clone(), input("desktop"), key("desktop"))
        .await
        .unwrap();
    let seq = find(&mut rpc, |item| match item {
        SessionItem::Durable {
            seq,
            event: SessionEvent::TurnStarted { turn: t, .. },
            ..
        } if t == turn => Some(seq),
        _ => None,
    })
    .await;
    assert_eq!(chat.until("user").await["text"], "desktop");
    let started = chat.until("started").await;
    assert_eq!(started["turn"], json!(turn));
    assert_eq!(started["seq"], seq);
    tx.send("before".into()).unwrap();
    assert_eq!(chat.until("delta").await["text"], "before");
    runtime.shutdown().await;
    drop((agent, rpc));
    tx.send(" after".into()).unwrap();
    drop(tx);
    assert_eq!(chat.until("assistant").await["text"], "before after");
    let ended = chat.until("ended").await;
    assert_eq!(ended["turn"], json!(turn));
    assert_eq!(ended["outcome"], "completed");
    a.stop().await;
}

#[tokio::test]
async fn conflicting_phone_decisions_return_the_actual_desktop_answers() {
    let dir = tempfile::tempdir().unwrap();
    let addr = free_addr();
    let (a, phone) = paired(dir.path(), Some(addr)).await;
    let (runtime, agent) = desktop(dir.path(), addr).await;
    let id = agent.create_session(opts(), key("desktop")).await.unwrap();
    let base = format!("sessions/{id}");
    let mut chat = phone.events(&format!("{base}/events")).await;
    a.llm.push([
        Step::Reply(vec![call(
            "1",
            "write_file",
            json!({"path":"note","content":"yes"}),
        )]),
        Step::Reply(vec![call("2", "ask_user", json!({"question":"What now?"}))]),
        Step::Reply(vec![text("done")]),
    ]);
    ok(phone.post(&format!("{base}/prompt"), prompt())).await;
    let approval = chat.until("approval").await["approval"].clone();
    expect(
        phone.post(
            &format!("{base}/respond"),
            json!({"approval":approval,"allow":true,"remember":"directory"}),
        ),
        Status::UNPROCESSABLE_ENTITY,
    )
    .await;
    agent
        .respond(
            id.clone(),
            serde_json::from_value(approval.clone()).unwrap(),
            Answer::approve(),
        )
        .await
        .unwrap();
    let respond = |allow: bool| {
        phone.post(
            &format!("{base}/respond"),
            json!({"approval":approval,"allow":allow}),
        )
    };
    ok(respond(true)).await;
    let conflict: Value = expect(respond(false), Status::CONFLICT)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(conflict["allow"], true);
    assert_eq!(chat.until("resolved").await["allow"], true);
    let question = chat.until("question").await["question"].clone();
    let reply = Reply::Text("continue".into());
    agent
        .answer(
            id,
            serde_json::from_value(question.clone()).unwrap(),
            reply.clone(),
        )
        .await
        .unwrap();
    let answer = |reply: Reply| {
        phone.post(
            &format!("{base}/answer"),
            json!({"question":question,"reply":reply}),
        )
    };
    ok(answer(reply.clone())).await;
    let conflict: Value = expect(answer(Reply::Skipped), Status::CONFLICT)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(conflict["reply"], json!(reply));
    assert_eq!(chat.until("answered").await["reply"], json!(reply));
    assert_eq!(chat.until("ended").await["outcome"], "completed");
    assert_eq!(fs::read_to_string(phone.root.join("note")).unwrap(), "yes");
    runtime.shutdown().await;
    a.stop().await;
}

#[tokio::test]
async fn cancel_requires_the_live_turn_of_that_exact_session() {
    let dir = tempfile::tempdir().unwrap();
    let (a, phone) = paired(dir.path(), None).await;
    let id = a.session("one").await;
    let other = a.session("two").await;
    a.llm
        .push([Step::Reply(vec![text("done")]), Step::Hang("working")]);
    let stale = a.prompt(&id, "old").await;
    assert_eq!(a.ended(&id, &stale).await, TurnOutcome::Completed);
    let current = a.prompt(&id, "current").await;
    a.streaming(&id).await;
    let cancel = |session: &SessionId, turn: &contract_agent::TurnId| {
        phone.post(&format!("sessions/{session}/cancel"), json!({"turn":turn}))
    };
    expect(cancel(&id, &stale), Status::NOT_FOUND).await;
    expect(cancel(&other, &current), Status::NOT_FOUND).await;
    ok(cancel(&id, &current)).await;
    assert!(matches!(
        a.ended(&id, &current).await,
        TurnOutcome::Cancelled { .. }
    ));
    expect(cancel(&id, &current), Status::NOT_FOUND).await;
    a.stop().await;
}

#[tokio::test]
async fn steer_reaches_the_current_turn_and_queue_starts_the_next() {
    let dir = tempfile::tempdir().unwrap();
    let (a, phone) = paired(dir.path(), None).await;
    let id = a.session("s").await;
    let base = format!("sessions/{id}");
    let mut chat = phone.events(&format!("{base}/events")).await;
    a.llm.push([
        Step::Reply(vec![call("1", "ask_user", json!({"question":"Ready?"}))]),
        Step::Reply(vec![text("first")]),
        Step::Reply(vec![text("second")]),
    ]);
    let turn = a.prompt(&id, "start").await;
    let question = chat.until("question").await;
    let path = format!("{base}/prompt");
    expect(phone.post(&path, prompt()), Status::CONFLICT).await;
    for (key, busy, text) in [
        ("00000000-0000-4000-8000-000000000003", "queue", "later"),
        ("00000000-0000-4000-8000-000000000004", "steer", "now"),
    ] {
        let result = ok(phone.post(&path, json!({"key":key,"busy":busy,"text":text}))).await;
        let queued = chat.until("queued").await;
        assert!(result["queued"].is_string());
        assert_eq!(queued["queued"], result["queued"]);
        assert_eq!(queued["how"], busy);
        assert_eq!(queued["text"], text);
    }
    ok(phone.post(
        &format!("{base}/answer"),
        json!({"question":question["question"],"reply":"skipped"}),
    ))
    .await;
    assert_eq!(chat.until("user").await["text"], "now");
    assert_eq!(chat.until("ended").await["turn"], json!(turn));
    assert_eq!(chat.until("user").await["text"], "later");
    let second = chat.until("started").await;
    assert_ne!(second["turn"], json!(turn));
    let ended = chat.until("ended").await;
    assert_eq!(ended["turn"], second["turn"]);
    assert_eq!(ended["outcome"], "completed");
    a.stop().await;
}

#[tokio::test]
async fn only_explicit_mobile_capabilities_are_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let (a, phone) = paired(dir.path(), None).await;
    let mut body = create(&phone.root);
    for mode in ["full", "accept_edits"] {
        body["mode"] = json!(mode);
        expect(phone.post("sessions", body.clone()), Status::BAD_REQUEST).await;
    }
    body["mode"] = json!("plan");
    body["agent"] = json!("creative");
    expect(phone.post("sessions", body.clone()), Status::BAD_REQUEST).await;
    body["agent"] = json!("default");
    body["model"] = json!("unlisted/private");
    expect(phone.post("sessions", body.clone()), Status::BAD_REQUEST).await;
    body["model"] = Value::Null;
    body["project"] = json!(dir.path());
    expect(
        phone.post("sessions", body.clone()),
        Status::UNPROCESSABLE_ENTITY,
    )
    .await;
    assert_eq!(ok(phone.get("sessions")).await, json!([]));
    body.as_object_mut().unwrap().remove("project");
    let created = ok(phone.post("sessions", body)).await;
    let id: SessionId = serde_json::from_value(created["id"].clone()).unwrap();
    let base = format!("sessions/{id}");
    assert_eq!(ok(phone.get(&base)).await["mode"], "plan");
    a.agent
        .set_mode(id, contract_agent::Mode::Full)
        .await
        .unwrap();
    expect(
        phone.post(&format!("{base}/prompt"), prompt()),
        Status::FORBIDDEN,
    )
    .await;
    for path in ["rpc", "terminal", "providers", "rules", "plugins"] {
        expect(phone.post(path, json!({})), Status::NOT_FOUND).await;
    }
    a.stop().await;
}
