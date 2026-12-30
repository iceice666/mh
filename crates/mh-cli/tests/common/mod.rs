//! The real plugins of the agent, with a model that follows a script.

#![allow(dead_code)]

pub mod remote;

use std::collections::VecDeque;
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use contract_agent::{
    AgentId, AgentRegistry, AgentService, Approvals, EventStream, RequestKey, SessionEvent,
    SessionId, SessionItem, SessionOpts, TurnId, TurnOutcome, UserInput,
};
use contract_auth::AuthKind;
use contract_llm::{
    Block, Llm, LlmError, LlmEvent, LlmRequest, LlmSink, ModelId, ModelInfo, Origin, Reply,
    StopReason, Usage,
};
use contract_session::{SessionStore, ToolCallId};
use contract_tools::ToolRegistry;
use futures_util::StreamExt as _;
use mh_core::{Context, Manifest, Plugin, Runtime, async_trait};
use mh_profile::Paths;
use tokio::sync::mpsc;

pub enum Step {
    /// A whole reply. Its text is streamed first.
    Reply(Vec<Block>),
    Cut(Vec<Block>, StopReason),
    Fail(LlmError),
    /// Streams this text and then never ends.
    Hang(&'static str),
    /// The first text is lost, and the second attempt goes on like `Hang`.
    RetryAndHang(&'static str, &'static str),
    /// Streams both texts, but the reply that was cut has only the first one.
    CutInText(&'static str, &'static str),
    /// Streams each text that comes, and is done when the sender is gone.
    Slow(mpsc::UnboundedReceiver<String>),
}

pub fn text(text: &str) -> Block {
    Block::Text {
        text: text.into(),
        phase: None,
    }
}

pub fn call(id: &str, name: &str, arguments: serde_json::Value) -> Block {
    Block::ToolCall {
        id: ToolCallId::new(id),
        name: name.into(),
        arguments: arguments.to_string(),
    }
}

#[derive(Clone, Default)]
pub struct FakeLlm {
    pub steps: Arc<Mutex<VecDeque<Step>>>,
    pub requests: Arc<Mutex<Vec<LlmRequest>>>,
    pub no_default_model: bool,
}

impl FakeLlm {
    pub fn push(&self, steps: impl IntoIterator<Item = Step>) {
        self.steps.lock().unwrap().extend(steps);
    }

    pub fn last_request(&self) -> LlmRequest {
        self.requests.lock().unwrap().last().unwrap().clone()
    }
}

#[async_trait]
impl Llm for FakeLlm {
    async fn call(&self, request: LlmRequest, sink: LlmSink) -> Result<Reply, LlmError> {
        let origin = Origin {
            model: request.model.clone(),
            auth: AuthKind::ApiKey,
        };
        self.requests.lock().unwrap().push(request);
        let step = self.steps.lock().unwrap().pop_front();
        let (content, stop) = match step.expect("the script has another step") {
            Step::Reply(content) => (content, StopReason::Done),
            Step::Cut(content, stop) => (content, stop),
            Step::Fail(error) => return Err(error),
            Step::CutInText(finished, rest) => {
                sink.send(LlmEvent::Text(finished.into()));
                sink.send(LlmEvent::Text(rest.into()));
                let content = vec![text(finished)];
                return Ok(Reply {
                    origin,
                    content,
                    stop: StopReason::MaxTokens,
                    usage: Usage::default(),
                });
            }
            Step::RetryAndHang(lost, text) => {
                sink.send(LlmEvent::Text(lost.into()));
                sink.send(LlmEvent::Retry {
                    error: "busy".into(),
                    wait: Duration::ZERO,
                });
                for part in text.split_inclusive(' ') {
                    sink.send(LlmEvent::Text(part.into()));
                }
                std::future::pending().await
            }
            Step::Slow(mut parts) => {
                let mut whole = String::new();
                while let Some(part) = parts.recv().await {
                    whole.push_str(&part);
                    sink.send(LlmEvent::Text(part));
                }
                return Ok(Reply {
                    origin,
                    content: vec![text(&whole)],
                    stop: StopReason::Done,
                    usage: Usage::default(),
                });
            }
            Step::Hang(text) => {
                sink.send(LlmEvent::Text(text.into()));
                std::future::pending().await
            }
        };
        for block in &content {
            if let Block::Text { text, .. } = block {
                sink.send(LlmEvent::Text(text.clone()));
            }
        }
        Ok(Reply {
            origin,
            content,
            stop,
            usage: Usage {
                input: 10,
                output: 1,
                ..Usage::default()
            },
        })
    }

    async fn models(&self) -> Vec<ModelInfo> {
        Vec::new()
    }

    fn default_model(&self) -> Option<ModelId> {
        (!self.no_default_model).then(|| "fake/default".parse().unwrap())
    }
}

#[async_trait]
impl Plugin for FakeLlm {
    fn manifest(&self) -> Manifest {
        Manifest::new("fake-llm").provides::<dyn Llm>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        ctx.provide::<dyn Llm>(Arc::new(self.clone()))?;
        Ok(())
    }
}

/// A plugin whose `apply` is a function.
pub struct FnPlugin<F> {
    pub manifest: Manifest,
    pub apply: F,
}

#[async_trait]
impl<F, Fut> Plugin for FnPlugin<F>
where
    F: Fn(Context) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = anyhow::Result<()>> + Send + 'static,
{
    fn manifest(&self) -> Manifest {
        self.manifest.clone()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        (self.apply)(ctx).await
    }
}

pub fn plugin<F, Fut>(manifest: Manifest, apply: F) -> Arc<dyn Plugin>
where
    F: Fn(Context) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = anyhow::Result<()>> + Send + 'static,
{
    Arc::new(FnPlugin { manifest, apply })
}

/// The Services, as a plugin gets them.
#[derive(Clone)]
pub struct Services {
    pub ctx: Context,
    pub agent: Arc<dyn AgentService>,
    pub agents: Arc<dyn AgentRegistry>,
    pub approvals: Arc<dyn Approvals>,
    pub tools: Arc<dyn ToolRegistry>,
    pub store: Arc<dyn SessionStore>,
}

pub struct App {
    pub runtime: Runtime,
    pub llm: FakeLlm,
    pub services: Services,
    pub agent: Arc<dyn AgentService>,
}

/// `dir` gets the directories of mh, and `dir/work` is the default working directory.
pub async fn app(dir: &Path, llm: FakeLlm, more: Vec<Arc<dyn Plugin>>) -> App {
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let paths = Paths::under(&dir.join("mh"));
    let cell = Arc::new(Mutex::new(None));
    let probe = {
        let cell = cell.clone();
        let manifest = Manifest::new("probe")
            .requires::<dyn AgentService>()
            .requires::<dyn AgentRegistry>()
            .requires::<dyn Approvals>()
            .requires::<dyn ToolRegistry>()
            .requires::<dyn SessionStore>();
        plugin(manifest, move |ctx| {
            let cell = cell.clone();
            async move {
                *cell.lock().unwrap() = Some(Services {
                    agent: ctx.require::<dyn AgentService>()?,
                    agents: ctx.require::<dyn AgentRegistry>()?,
                    approvals: ctx.require::<dyn Approvals>()?,
                    tools: ctx.require::<dyn ToolRegistry>()?,
                    store: ctx.require::<dyn SessionStore>()?,
                    ctx,
                });
                Ok(())
            }
        })
    };
    let own = paths.all().map(|dir| dir.to_path_buf());
    let mut plugins: Vec<Arc<dyn Plugin>> = vec![
        Arc::new(session_sqlite::SessionSqlite::new(paths.data.clone())),
        Arc::new(llm.clone()),
        Arc::new(tools_core::ToolsCore::new(paths.data.clone())),
        Arc::new(tool_fs::ToolFs::new(own.into())),
        Arc::new(agent_default::AgentDefault::new(work)),
        probe,
    ];
    plugins.extend(more);
    let runtime = mh_cli::launch(Runtime::new(), plugins).await.unwrap();
    let services: Services = cell.lock().unwrap().take().unwrap();
    App {
        runtime,
        llm,
        agent: services.agent.clone(),
        services,
    }
}

pub fn key(key: &str) -> RequestKey {
    RequestKey(key.into())
}

pub fn opts() -> SessionOpts {
    SessionOpts {
        agent: AgentId::new("default"),
        model: None,
        parent: None,
        cwd: None,
    }
}

pub fn input(text: &str) -> UserInput {
    UserInput { text: text.into() }
}

impl App {
    pub async fn session(&self, name: &str) -> SessionId {
        self.agent.create_session(opts(), key(name)).await.unwrap()
    }

    pub async fn prompt(&self, session: &SessionId, name: &str) -> TurnId {
        let prompt = self.agent.prompt(session.clone(), input(name), key(name));
        prompt.await.unwrap()
    }

    /// Everything in the log now.
    pub async fn log(&self, session: &SessionId) -> Vec<SessionEvent> {
        let mut events = self.agent.subscribe(session.clone(), None).await.unwrap();
        let mut log = Vec::new();
        loop {
            match soon(events.next()).await.expect("the stream goes on") {
                SessionItem::Durable { event, .. } => log.push(event),
                SessionItem::Snapshot(_) => return log,
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    /// Waits until the turn has ended.
    pub async fn ended(&self, session: &SessionId, turn: &TurnId) -> TurnOutcome {
        let mut events = self.agent.subscribe(session.clone(), None).await.unwrap();
        find(&mut events, |item| match item {
            SessionItem::Durable {
                event:
                    SessionEvent::TurnEnded {
                        turn: ended,
                        outcome,
                        ..
                    },
                ..
            } if ended == *turn => Some(outcome),
            _ => None,
        })
        .await
    }

    /// Waits until the model has streamed something in this turn.
    pub async fn streaming(&self, session: &SessionId) {
        let mut events = self.agent.subscribe(session.clone(), None).await.unwrap();
        find(&mut events, |item| match item {
            SessionItem::Snapshot(Some(reply)) if !reply.text.is_empty() => Some(()),
            SessionItem::Live(_) => Some(()),
            _ => None,
        })
        .await;
    }

    pub async fn stop(self) {
        drop((self.services, self.agent));
        self.runtime.shutdown().await;
    }
}

/// Fails instead of hanging.
pub async fn soon<T>(work: impl Future<Output = T>) -> T {
    let limit = Duration::from_secs(20);
    let result = tokio::time::timeout(limit, work).await;
    result.expect("this should have happened by now")
}

pub async fn find<T>(events: &mut EventStream, pick: impl Fn(SessionItem) -> Option<T>) -> T {
    soon(async {
        loop {
            let item = events.next().await.expect("the stream goes on");
            if let Some(found) = pick(item) {
                return found;
            }
        }
    })
    .await
}

/// The rules of `plans/agent.md` for a log, at the end of every turn.
pub fn check_log(log: &[SessionEvent]) {
    let mut calls = Vec::new();
    let mut approvals = Vec::new();
    let mut children = Vec::new();
    let mut open = None;
    for event in log {
        match event {
            SessionEvent::TurnStarted { turn, .. } => {
                assert_eq!(open, None, "a turn starts in another one");
                open = Some(turn);
            }
            SessionEvent::AssistantMessage {
                content,
                incomplete,
                ..
            } => {
                for block in content {
                    match block {
                        Block::ToolCall { id, .. } => calls.push(id),
                        Block::Text { .. } => continue,
                        Block::Reasoning { .. } => {}
                    }
                    assert!(!incomplete, "an incomplete reply has only text");
                }
            }
            SessionEvent::ToolResult { call, .. } => {
                let at = calls.iter().position(|id| *id == call);
                calls.remove(at.expect("a result belongs to a call"));
            }
            SessionEvent::ApprovalRequested { approval, .. } => approvals.push(approval),
            SessionEvent::ApprovalResolved { approval, .. } => {
                let at = approvals.iter().position(|id| *id == approval);
                approvals.remove(at.expect("an answer belongs to a request"));
            }
            SessionEvent::ChildSessionStarted { session, .. } => children.push(session),
            SessionEvent::ChildSessionEnded { session, .. } => children.retain(|c| *c != session),
            SessionEvent::TurnEnded { turn, .. } => {
                assert_eq!(open.take(), Some(turn));
                assert!(calls.is_empty(), "calls without a result: {calls:?}");
                assert!(approvals.is_empty(), "requests without an answer");
                assert!(children.is_empty(), "children without an end");
            }
            _ => {}
        }
    }
    assert_eq!(open, None, "the last turn has no end");
}
