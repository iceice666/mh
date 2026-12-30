//! Model calls through `llm-core`, with a protocol plugin that follows a script.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use contract_auth::{AuthError, AuthKind, Credentials, ProviderId, Secret};
use contract_llm::{
    Block, Llm, LlmError, LlmErrorKind, LlmEvent, LlmProtocols, LlmRequest, LlmSink, Message,
    Origin, Protocol, ProtocolReply, ProtocolRequest, Reply, StopReason, Usage,
};
use contract_session::SessionId;
use llm_core::LlmCore;
use mh_core::{Context, Manifest, Plugin, Runtime, async_trait};
use mh_profile::Profiles;
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

type Step = Result<ProtocolReply, LlmError>;

#[derive(Default)]
struct Script {
    steps: VecDeque<Step>,
    requests: Vec<ProtocolRequest>,
    llm: Option<Arc<dyn Llm>>,
}

/// The protocol plugin, and the way of the test to the `Llm`.
struct Fake(Arc<Mutex<Script>>);

#[async_trait]
impl Plugin for Fake {
    fn manifest(&self) -> Manifest {
        Manifest::new("fake")
            .requires::<dyn Llm>()
            .requires::<dyn LlmProtocols>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let script = self.0.clone();
        let run = ctx.callback(move |(request, sink): (ProtocolRequest, LlmSink)| {
            let script = script.clone();
            async move {
                sink.send(LlmEvent::Text("text".into()));
                let mut script = script.lock().unwrap();
                script.requests.push(request);
                script.steps.pop_front().expect("another step")
            }
        });
        let protocols = ctx.require::<dyn LlmProtocols>()?;
        protocols.register(&ctx, Protocol::OpenaiResponses, run)?;
        self.0.lock().unwrap().llm = Some(ctx.require::<dyn Llm>()?);
        let script = self.0.clone();
        ctx.effect(async move { drop(script.lock().unwrap().llm.take()) })?;
        Ok(())
    }
}

/// Keeps the tokens in the place of `auth-siwc`.
#[derive(Clone, Default)]
struct Tokens {
    gives: Arc<Mutex<VecDeque<Result<&'static str, AuthError>>>>,
    revoked: Arc<Mutex<Vec<Secret>>>,
}

#[async_trait]
impl Credentials for Tokens {
    async fn access_token(&self, provider: ProviderId) -> Result<Secret, AuthError> {
        assert_eq!(provider.as_str(), "openai");
        let next = self.gives.lock().unwrap().pop_front();
        next.expect("another token").map(Secret::new)
    }

    async fn revoked(&self, _: ProviderId, token: &Secret) {
        self.revoked.lock().unwrap().push(token.clone());
    }
}

#[async_trait]
impl Plugin for Tokens {
    fn manifest(&self) -> Manifest {
        Manifest::new("tokens").provides::<dyn Credentials>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        ctx.provide::<dyn Credentials>(Arc::new(self.clone()))?;
        Ok(())
    }
}

struct Setup {
    _dir: tempfile::TempDir,
    runtime: Runtime,
    script: Arc<Mutex<Script>>,
    llm: Arc<dyn Llm>,
}

const PROFILE: &str = r#"[profile]
plugins = ["llm-core"]
[plugin.llm-core]
providers = ["p"]
default_model = "p/m"
[plugin.llm-core.provider.p]
base_url = { openai-responses = "http://base/", openai-chat = "http://chat" }
headers = { X-Extra = "1" }
session_header = "x-session"
[plugin.llm-core.provider.p.models]
m = { protocol = "openai-responses", context_window = 5 }
chat = { protocol = "openai-chat" }
claude-b = { protocol = "openai-responses" }
[plugin.llm-core.provider.p.models."org/m"]
protocol = "openai-responses"
"#;

async fn setup(steps: Vec<Step>) -> Setup {
    setup_with(PROFILE, steps, None).await
}

async fn setup_with(profile: &str, steps: Vec<Step>, tokens: Option<Tokens>) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("keys")).unwrap();
    std::fs::write(dir.path().join("keys/p"), "the-key").unwrap();
    std::fs::write(dir.path().join("t.toml"), profile).unwrap();
    let profiles = Profiles {
        builtin: &[],
        dir: dir.path().to_path_buf(),
    };
    let profile = profiles.read("t").unwrap();
    let config = profile.plugins(&["llm-core"]).unwrap().remove(0).config;

    let script = Arc::new(Mutex::new(Script {
        steps: steps.into(),
        ..Script::default()
    }));
    let runtime = Runtime::new();
    let core = LlmCore::new(&config, dir.path().to_path_buf()).unwrap();
    runtime.add(Arc::new(core)).unwrap();
    if let Some(tokens) = tokens {
        runtime.add(Arc::new(tokens)).unwrap();
    }
    runtime.add(Arc::new(Fake(script.clone()))).unwrap();
    runtime.start().await.unwrap();
    let llm = script.lock().unwrap().llm.clone().expect("the plugins run");
    Setup {
        _dir: dir,
        runtime,
        script,
        llm,
    }
}

impl Setup {
    async fn call(
        &self,
        model: &str,
        messages: Vec<Message>,
    ) -> (Result<Reply, LlmError>, Vec<LlmEvent>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let seen = events.clone();
        let request = LlmRequest {
            session: SessionId::new("s-1"),
            model: model.parse().unwrap(),
            system: "sys".into(),
            messages,
            tools: Vec::new(),
        };
        let sink = LlmSink::new(move |event| seen.lock().unwrap().push(event));
        let result = self.llm.call(request, sink).await;
        let events = events.lock().unwrap().clone();
        (result, events)
    }
}

fn reply() -> ProtocolReply {
    ProtocolReply {
        content: vec![],
        stop: StopReason::Done,
        usage: Usage::default(),
    }
}

fn temporary(retry_after: Option<u64>) -> Step {
    Err(LlmError {
        retry_after: retry_after.map(Duration::from_secs),
        ..LlmError::new(LlmErrorKind::Temporary, "busy")
    })
}

fn retries(events: &[LlmEvent]) -> Vec<u64> {
    let wait = |event: &LlmEvent| match event {
        LlmEvent::Retry { wait, .. } => Some(wait.as_secs()),
        LlmEvent::Text(_) => None,
    };
    events.iter().filter_map(wait).collect()
}

#[tokio::test(start_paused = true)]
async fn temporary_failures_are_tried_again() {
    let s = setup(vec![temporary(None), temporary(Some(7)), Ok(reply())]).await;
    let (result, events) = s.call("p/m", vec![]).await;
    assert!(result.is_ok());
    assert_eq!(retries(&events), [1, 7]);

    // Four attempts, then the error.
    s.script.lock().unwrap().steps = (0..4).map(|_| temporary(None)).collect();
    let (result, events) = s.call("p/m", vec![]).await;
    assert_eq!(result.unwrap_err().message, "busy");
    assert_eq!(retries(&events), [1, 2, 4]);

    // A wait that is too long, and an error that stays.
    let refused = Err(LlmError::new(LlmErrorKind::Refused, "no"));
    for step in [temporary(Some(4000)), refused] {
        s.script.lock().unwrap().steps = [step].into();
        let (result, events) = s.call("p/m", vec![]).await;
        assert!(result.is_err());
        assert!(retries(&events).is_empty());
    }
    s.runtime.shutdown().await;
}

#[tokio::test]
async fn the_protocol_gets_what_the_provider_table_says() {
    let s = setup(vec![Ok(reply()), Ok(reply())]).await;
    s.call("p/m", vec![]).await.0.unwrap();
    s.call("p/org/m", vec![]).await.0.unwrap();
    let requests = std::mem::take(&mut s.script.lock().unwrap().requests);
    assert_eq!(requests[0].base_url, "http://base");
    assert_eq!(requests[0].secret.expose(), "the-key");
    let headers = [("x-extra", "1"), ("x-session", "s-1")];
    assert_eq!(
        requests[0].headers,
        headers.map(|(k, v)| (k.into(), v.into()))
    );
    assert_eq!(requests[1].model, "org/m");

    for (model, expected) in [
        ("q/m", "the provider `q` is not enabled"),
        ("p/none", "has no model `none`"),
        ("p/chat", "needs the protocol `openai-chat`"),
    ] {
        let error = s.call(model, vec![]).await.0.unwrap_err();
        assert_eq!(error.kind, LlmErrorKind::Unavailable);
        assert!(error.message.contains(expected), "{}", error.message);
    }
    let models = s.llm.models().await;
    let window = models.iter().find(|m| m.id.model == "m").unwrap();
    assert_eq!((models.len(), window.context_window), (4, Some(5)));
    s.runtime.shutdown().await;
}

#[tokio::test]
async fn reasoning_goes_back_only_to_its_origin() {
    let s = setup(vec![Ok(reply())]).await;
    let message = |model: &str, auth| Message::Assistant {
        origin: Some(Origin {
            model: model.parse().unwrap(),
            auth,
        }),
        content: vec![
            Block::Reasoning { data: json!(model) },
            Block::Text {
                text: "t".into(),
                phase: None,
            },
        ],
    };
    let messages = vec![
        message("p/m", AuthKind::ApiKey),
        message("p/org/m", AuthKind::ApiKey),
        message("p/m", AuthKind::Siwc),
    ];
    s.call("p/m", messages).await.0.unwrap();
    let request = s.script.lock().unwrap().requests.remove(0);
    let sizes: Vec<usize> = request
        .messages
        .iter()
        .map(|message| match message {
            Message::Assistant { content, .. } => content.len(),
            _ => 0,
        })
        .collect();
    assert_eq!(sizes, [2, 1, 1]);
    s.runtime.shutdown().await;
}

#[tokio::test]
async fn the_claude_models_of_a_provider_share_their_reasoning() {
    let s = setup(vec![Ok(reply()), Ok(reply())]).await;
    let from = |model: &str| Message::Assistant {
        origin: Some(Origin {
            model: model.parse().unwrap(),
            auth: AuthKind::ApiKey,
        }),
        content: vec![Block::Reasoning { data: json!(1) }],
    };
    let history = vec![from("p/claude-a"), from("q/claude-a"), from("p/m")];
    let kept = async |model: &str| {
        s.call(model, history.clone()).await.0.unwrap();
        let request = s.script.lock().unwrap().requests.remove(0);
        let sizes = request.messages.iter().map(|message| match message {
            Message::Assistant { content, .. } => content.len(),
            _ => 0,
        });
        sizes.sum::<usize>()
    };
    assert_eq!(kept("p/claude-b").await, 1);
    assert_eq!(kept("p/org/m").await, 0);
    s.runtime.shutdown().await;
}

const PLAN: &str = r#"[profile]
plugins = ["llm-core"]
[plugin.llm-core]
providers = ["openai"]
[plugin.llm-core.auth]
openai = "siwc"
[plugin.llm-core.provider.openai]
base_url = { openai-responses = "BASE" }
"#;

#[tokio::test(start_paused = true)]
async fn sign_in_with_chatgpt() {
    let error = |kind| Err(LlmError::new(kind, "why"));
    let tokens = Tokens::default();
    let steps = vec![
        Ok(reply()),
        error(LlmErrorKind::Refused),
        error(LlmErrorKind::Revoked),
    ];
    let profile = PLAN.replace("BASE", "http://base");
    let s = setup_with(&profile, steps, Some(tokens.clone())).await;
    let give = |token| tokens.gives.lock().unwrap().push_back(token);
    let provider = || ProviderId::new("openai");

    // A token that cannot be refreshed now is tried again.
    give(Err(AuthError::Temporary("later".into())));
    give(Ok("one"));
    let (result, events) = s.call("openai/m", vec![]).await;
    assert_eq!(result.unwrap().origin.auth, AuthKind::Siwc);
    assert_eq!(retries(&events), [1]);
    let request = s.script.lock().unwrap().requests.remove(0);
    assert_eq!(request.auth, AuthKind::Siwc);
    assert_eq!(request.secret.expose(), "one");

    // A plan that is used up is `Refused`.
    give(Ok("two"));
    let (result, events) = s.call("openai/m", vec![]).await;
    assert_eq!(result.unwrap_err().kind, LlmErrorKind::Refused);
    assert!(retries(&events).is_empty());

    give(Ok("three"));
    let (result, events) = s.call("openai/m", vec![]).await;
    let error = result.unwrap_err();
    assert_eq!(error.kind, LlmErrorKind::Auth);
    assert!(error.message.contains("mh auth login openai"), "{error}");
    assert!(retries(&events).is_empty());
    assert_eq!(*tokens.revoked.lock().unwrap(), [Secret::new("three")]);

    give(Err(AuthError::NotSignedIn(provider())));
    let error = s.call("openai/m", vec![]).await.0.unwrap_err();
    assert_eq!(error.kind, LlmErrorKind::Auth);
    assert_eq!(s.script.lock().unwrap().requests.len(), 2);
    s.runtime.shutdown().await;
}

#[tokio::test]
async fn the_models_of_a_plan() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut head = vec![0; 4096];
        let n = socket.read(&mut head).await.unwrap();
        let body = json!({"models": [
            {"slug": "a", "visibility": "list", "context_window": 9},
            {"slug": "b", "visibility": "hide"},
        ]});
        let answer = format!("HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n{body}");
        socket.write_all(answer.as_bytes()).await.unwrap();
        String::from_utf8_lossy(&head[..n]).to_lowercase()
    });
    let tokens = Tokens::default();
    tokens.gives.lock().unwrap().push_back(Ok("the-token"));
    let profile = PLAN.replace("BASE", &base);
    let s = setup_with(&profile, vec![], Some(tokens)).await;
    let models = s.llm.models().await;
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id.to_string(), "openai/a");
    assert_eq!(models[0].context_window, Some(9));
    let head = server.await.unwrap();
    assert!(head.starts_with("get /v1/models "), "{head}");
    assert!(head.contains("authorization: bearer the-token"), "{head}");
    s.runtime.shutdown().await;
}
