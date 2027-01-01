//! The real plugins of the agent, with a model that follows a script.

#![allow(dead_code)]

pub mod git;
pub mod remote;

use std::collections::VecDeque;
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use contract_agent::{
    AgentError, AgentId, AgentRegistry, AgentService, Approvals, EventStream, Prompted, RequestKey,
    SessionEvent, SessionId, SessionItem, SessionOpts, TurnId, TurnOutcome, UserInput, WhenBusy,
};
use contract_auth::{AuthKind, ProviderId, Secret};
use contract_llm::{
    Block, KeySource, Llm, LlmError, LlmErrorKind, LlmEvent, LlmRequest, LlmSink, ModelId,
    ModelInfo, Origin, ProviderInfo, Reply, StopReason, Usage,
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
    /// Streams the reasoning and then the reply.
    Think(&'static str, Vec<Block>),
    /// Fails once with this error, tells the sink, and then gives the reply.
    Retry(&'static str, Vec<Block>),
    /// A reply of a model with a price: the call cost this many dollars.
    Priced(Vec<Block>, f64),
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

/// A provider, and the key that it got. `None` took the key away.
pub type SetKey = (String, Option<String>);

#[derive(Clone, Default)]
pub struct FakeLlm {
    pub steps: Arc<Mutex<VecDeque<Step>>>,
    pub requests: Arc<Mutex<Vec<LlmRequest>>>,
    pub no_default_model: bool,
    /// What `models` returns.
    pub models: Arc<Mutex<Vec<ModelInfo>>>,
    /// `models` gives no answer while a test holds this.
    pub hold_models: Arc<tokio::sync::Mutex<()>>,
    /// The keys that were set, the newest last.
    pub keys: Arc<Mutex<Vec<SetKey>>>,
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
        let mut cost = None;
        let (content, stop) = match step.expect("the script has another step") {
            Step::Reply(content) => (content, StopReason::Done),
            Step::Priced(content, usd) => {
                cost = Some(contract_llm::Cost { usd });
                (content, StopReason::Done)
            }
            Step::Think(reasoning, content) => {
                for part in reasoning.split_inclusive(' ') {
                    sink.send(LlmEvent::Reasoning(part.into()));
                }
                (content, StopReason::Done)
            }
            Step::Retry(error, content) => {
                sink.send(LlmEvent::Text("lost".into()));
                sink.send(LlmEvent::Retry {
                    error: error.into(),
                    wait: Duration::from_millis(1500),
                });
                (content, StopReason::Done)
            }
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
                cost,
                ..Usage::default()
            },
        })
    }

    async fn models(&self) -> Vec<ModelInfo> {
        let _held = self.hold_models.lock().await;
        self.models.lock().unwrap().clone()
    }

    fn default_model(&self) -> Option<ModelId> {
        (!self.no_default_model).then(|| "fake/default".parse().unwrap())
    }

    fn providers(&self) -> Vec<ProviderInfo> {
        let has_key = matches!(self.keys.lock().unwrap().last(), Some((_, Some(_))));
        vec![ProviderInfo {
            id: ProviderId::new("fake"),
            auth: AuthKind::ApiKey,
            key: match has_key {
                true => KeySource::File,
                false => KeySource::None,
            },
        }]
    }

    async fn set_api_key(&self, provider: ProviderId, key: Option<Secret>) -> Result<(), LlmError> {
        if provider.as_str() != "fake" {
            let message = format!("the provider `{provider}` is not enabled");
            return Err(LlmError::new(LlmErrorKind::Refused, message));
        }
        let key = key.map(|key| key.expose().to_string());
        let mut keys = self.keys.lock().unwrap();
        keys.push((provider.to_string(), key));
        Ok(())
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
    app_with(dir, llm, more, None).await
}

/// `small` is the model of the agent for summaries and titles.
pub async fn app_with(
    dir: &Path,
    llm: FakeLlm,
    more: Vec<Arc<dyn Plugin>>,
    small: Option<&str>,
) -> App {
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
        Arc::new(
            agent_default::AgentDefault::new(work, paths.config.clone(), paths.data.clone())
                .with_small_model(small.map(|model| model.parse().unwrap())),
        ),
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
    SessionOpts::new(AgentId::new("default"))
}

/// `prompt` for a session that is expected to run no turn: it starts one.
#[async_trait]
pub trait PromptNow {
    async fn prompt_now(
        &self,
        session: SessionId,
        input: UserInput,
        key: RequestKey,
    ) -> Result<TurnId, AgentError>;
}

#[async_trait]
impl PromptNow for dyn AgentService {
    async fn prompt_now(
        &self,
        session: SessionId,
        input: UserInput,
        key: RequestKey,
    ) -> Result<TurnId, AgentError> {
        let prompted = self.prompt(session, input, key, WhenBusy::Reject).await?;
        match prompted {
            Prompted::Turn(turn) => Ok(turn),
            Prompted::Queued(queued) => panic!("the input waits as {queued}"),
        }
    }
}

pub fn input(text: &str) -> UserInput {
    UserInput::new(text)
}

impl App {
    pub async fn session(&self, name: &str) -> SessionId {
        self.agent.create_session(opts(), key(name)).await.unwrap()
    }

    pub async fn prompt(&self, session: &SessionId, name: &str) -> TurnId {
        let prompt = self
            .agent
            .prompt_now(session.clone(), input(name), key(name));
        prompt.await.unwrap()
    }

    /// Sends an input to a session that runs a turn.
    pub async fn queue(&self, session: &SessionId, name: &str, busy: WhenBusy) -> Prompted {
        let prompt = self
            .agent
            .prompt(session.clone(), input(name), key(name), busy);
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
    let mut questions = Vec::new();
    let mut children = Vec::new();
    let mut waiting = Vec::new();
    let mut open = None;
    for event in log {
        match event {
            SessionEvent::InputQueued { queued, .. } => {
                assert!(open.is_some(), "an input waits without a turn");
                waiting.push(queued);
            }
            SessionEvent::InputUnqueued { queued, .. }
            | SessionEvent::UserMessage {
                queued: Some(queued),
                ..
            } => {
                let at = waiting.iter().position(|id| *id == queued);
                waiting.remove(at.expect("the input waited"));
            }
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
            SessionEvent::QuestionAsked { question, .. } => questions.push(question),
            SessionEvent::QuestionAnswered { question, .. } => {
                let at = questions.iter().position(|id| *id == question);
                questions.remove(at.expect("a reply belongs to a question"));
            }
            SessionEvent::ChildSessionStarted { session, .. } => children.push(session),
            SessionEvent::ChildSessionEnded { session, .. } => children.retain(|c| *c != session),
            SessionEvent::TurnEnded { turn, outcome, .. } => {
                assert_eq!(open.take(), Some(turn));
                if *outcome != TurnOutcome::Completed {
                    assert!(waiting.is_empty(), "inputs wait after a turn that stopped");
                }
                assert!(calls.is_empty(), "calls without a result: {calls:?}");
                assert!(approvals.is_empty(), "requests without an answer");
                assert!(questions.is_empty(), "questions without a reply");
                assert!(children.is_empty(), "children without an end");
            }
            _ => {}
        }
    }
    assert_eq!(open, None, "the last turn has no end");
    assert!(waiting.is_empty(), "inputs wait, and no turn runs");
}
