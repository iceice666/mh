use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use contract_agent::{
    AgentDef, AgentError, AgentId, AgentInfo, AgentRegistry, AgentService, Answer, ApprovalId,
    ApprovalRequest, Approvals, EventStream, Listing, MAX_INPUT_BYTES, MAX_NAMES, MAX_PAGE,
    ModelId, ModelInfo, RegisterError, RequestKey, Result, Seq, SessionCursor, SessionEvent,
    SessionId, SessionInfo, SessionListStream, SessionOpts, SessionPage, TurnId, UserInput,
};
use contract_llm::Llm;
use contract_session::SessionStore;
use contract_tools::ToolRegistry;
use mh_core::{CancellationToken, Context, async_trait};
use tokio::sync::{broadcast, oneshot};

use crate::follow;
use crate::session::{ApprovalState, Running, Session, decode, from_home};
use crate::turn::Turn;

/// How many changes a slow `watch_sessions` can be behind before it starts again.
const LIST_CAPACITY: usize = 1024;

pub struct Service {
    pub ctx: Context,
    pub llm: Arc<dyn Llm>,
    pub tools: Arc<dyn ToolRegistry>,
    pub store: Arc<dyn SessionStore>,
    /// Cancelled when the plugin is gone and nothing more comes.
    pub gone: CancellationToken,
    /// The sessions that changed.
    pub changes: broadcast::Sender<SessionId>,
    default_cwd: Option<PathBuf>,
    state: Mutex<State>,
    /// One `create_session` at a time, so that two with the same key make one session.
    creating: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct State {
    sessions: HashMap<SessionId, Arc<Session>>,
    /// The keys of `create_session`.
    keys: HashMap<RequestKey, SessionId>,
    turns: HashMap<TurnId, SessionId>,
    agents: BTreeMap<AgentId, Agent>,
}

#[derive(Clone)]
pub struct Agent {
    pub def: Arc<AgentDef>,
    /// Cancelled when the plugin that registered it stops.
    pub gone: CancellationToken,
}

pub fn internal(error: impl std::fmt::Display) -> AgentError {
    AgentError::Internal(error.to_string())
}

fn not_found(what: &str) -> AgentError {
    AgentError::NotFound(what.to_string())
}

impl Service {
    /// Reads what the log says about all sessions.
    pub async fn load(
        ctx: &Context,
        default_cwd: Option<PathBuf>,
        gone: CancellationToken,
    ) -> anyhow::Result<Arc<Self>> {
        let store = ctx.require::<dyn SessionStore>()?;
        let mut state = State::default();
        let mut events = store.read_kinds(&[SessionEvent::SESSION_CREATED]).await?;
        for stored in events.drain(..) {
            let (id, at) = (stored.session.clone(), stored.at);
            let made = decode(stored).and_then(|created| Session::new(id.clone(), at, created));
            if let Some((key, session)) = made {
                state.keys.insert(key, id.clone());
                state.sessions.insert(id, Arc::new(session));
            }
        }
        let kinds = [
            SessionEvent::TURN_STARTED,
            SessionEvent::MODEL_CHANGED,
            SessionEvent::APPROVAL_RESOLVED,
            SessionEvent::TURN_ENDED,
        ];
        let mut events = store.read_kinds(&kinds).await?;
        events.extend(store.read_first(SessionEvent::USER_MESSAGE).await?);
        for stored in events {
            let (id, seq, at) = (stored.session.clone(), stored.seq, stored.at);
            let (Some(session), Some(event)) = (state.sessions.get(&id), decode(stored)) else {
                continue;
            };
            session.data().apply(seq, at, &event);
            if let SessionEvent::TurnStarted { turn, .. } = event {
                state.turns.insert(turn, id);
            }
        }
        for head in store.heads().await? {
            if let Some(session) = state.sessions.get(&head.session) {
                let mut data = session.data();
                data.last_seq = head.last_seq;
                data.updated_at = head.updated_at;
            }
        }
        Ok(Arc::new(Self {
            llm: ctx.require::<dyn Llm>()?,
            tools: ctx.require::<dyn ToolRegistry>()?,
            ctx: ctx.clone(),
            store,
            gone,
            changes: broadcast::Sender::new(LIST_CAPACITY),
            default_cwd,
            state: Mutex::new(state),
            creating: tokio::sync::Mutex::new(()),
        }))
    }

    /// Never held across an `.await`, and never taken while a session is locked.
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn session(&self, id: &SessionId) -> Result<Arc<Session>> {
        let session = self.state().sessions.get(id).cloned();
        session.ok_or_else(|| not_found("session"))
    }

    /// For a request. The parent knows a child a moment before it can be used, and
    /// `creating` is held until then.
    async fn find(&self, id: &SessionId) -> Result<Arc<Session>> {
        if let Ok(session) = self.session(id) {
            return Ok(session);
        }
        let _creating = self.creating.lock().await;
        self.session(id)
    }

    pub fn sessions(&self) -> Vec<Arc<Session>> {
        self.state().sessions.values().cloned().collect()
    }

    fn agent(&self, id: &AgentId) -> Option<Agent> {
        let agent = self.state().agents.get(id).cloned();
        agent.filter(|agent| !agent.gone.is_cancelled())
    }

    /// The model that the next turn of the session uses.
    fn model(&self, session: &Session) -> Option<ModelId> {
        let own = session.data().model.clone();
        own.or_else(|| self.agent(&session.agent)?.def.model.clone())
            .or_else(|| self.llm.default_model())
    }

    pub fn info(&self, session: &Session) -> SessionInfo {
        let model = self.model(session);
        let data = session.data();
        SessionInfo {
            id: session.id.clone(),
            agent: session.agent.clone(),
            model,
            parent: session.parent.clone(),
            cwd: session.cwd.clone(),
            title: data.title.clone().unwrap_or_default(),
            state: data.state(),
            last_seq: data.last_seq,
            updated_at: data.updated_at,
        }
    }

    pub fn changed(&self, session: &SessionId) {
        // An error means that nobody watches.
        let _ = self.changes.send(session.clone());
    }

    /// Writes a batch. The caller holds `session.log`, and it must be in a task of this
    /// plugin: a write whose future is dropped can still happen.
    pub async fn append(&self, session: &Session, events: &[SessionEvent]) -> Result<Seq> {
        let new = events.iter().map(SessionEvent::to_new).collect();
        let stored = self.store.append(&session.id, new).await;
        let stored = stored.map_err(internal)?;
        let last = {
            let mut data = session.data();
            for (stored, event) in stored.iter().zip(events) {
                data.apply(stored.seq, stored.at, event);
            }
            data.last_seq
        };
        self.changed(&session.id);
        Ok(last)
    }

    /// Runs a request in a task of its own, so that it is finished also when the caller
    /// goes away.
    async fn detached<T: Send + 'static>(
        self: &Arc<Self>,
        request: impl Future<Output = Result<T>> + Send + 'static,
    ) -> Result<T> {
        let stopping = || AgentError::Internal("the agent plugin is stopping".to_string());
        let (reply, result) = oneshot::channel();
        let task = async move {
            let _ = reply.send(request.await);
        };
        self.ctx.spawn(task).map_err(|_| stopping())?;
        result.await.map_err(|_| stopping())?
    }

    /// The real path of a working directory. `None` is the default one.
    fn directory(&self, path: Option<&Path>) -> Result<PathBuf> {
        let path = match path {
            Some(path) => from_home(path),
            None => self.default_cwd.clone().ok_or(AgentError::NoDirectory)?,
        };
        if !path.is_absolute() {
            return Err(invalid(&path, "the path is not absolute"));
        }
        let real = std::fs::canonicalize(&path).map_err(|e| invalid(&path, e))?;
        if !real.is_dir() {
            return Err(invalid(&path, "not a directory"));
        }
        Ok(real)
    }

    fn list(&self, path: Option<&Path>) -> Result<Listing> {
        let path = self.directory(path)?;
        let entries = std::fs::read_dir(&path).map_err(|e| invalid(&path, e))?;
        let names = entries.filter_map(|entry| {
            let entry = entry.ok()?;
            // This follows links, and leaves out names that no client could send back.
            let name = entry.file_name().into_string().ok()?;
            entry.path().is_dir().then_some(name)
        });
        let mut names: Vec<String> = names.collect();
        names.sort_by_cached_key(|name| (name.to_lowercase(), name.clone()));
        let is_cut = names.len() > MAX_NAMES;
        names.truncate(MAX_NAMES);
        Ok(Listing {
            parent: path.parent().map(Path::to_path_buf),
            path,
            names,
            is_cut,
        })
    }

    async fn create(self: Arc<Self>, opts: SessionOpts, key: RequestKey) -> Result<SessionId> {
        let _creating = self.creating.lock().await;
        let known = self.state().keys.get(&key).cloned();
        if let Some(id) = known {
            let same = self.session(&id)?.was_made_with(&opts);
            return if same {
                Ok(id)
            } else {
                Err(AgentError::KeyConflict)
            };
        }
        if self.agent(&opts.agent).is_none() {
            return Err(AgentError::AgentUnavailable(opts.agent));
        }
        let cwd_is_default = opts.cwd.is_none();
        let cwd = self.directory(opts.cwd.as_deref())?;

        // The log of the parent stays locked, so that its turn cannot end in between.
        let parent = match &opts.parent {
            Some(parent) => Some((self.session(&parent.session)?, parent.turn.clone())),
            None => None,
        };
        let _log = match &parent {
            Some((session, turn)) => {
                let log = session.log.lock().await;
                if self.state().turns.get(turn) != Some(&session.id) {
                    return Err(not_found("turn"));
                }
                session.token_of(turn).ok_or(AgentError::SessionClosed)?;
                Some(log)
            }
            None => None,
        };

        let id = SessionId::random();
        // First the parent. When the rest does not happen, its turn ends this child as
        // `Unused`. The other way round, the parent would never know about it.
        if let Some((parent, turn)) = &parent {
            let started = SessionEvent::ChildSessionStarted {
                session: id.clone(),
                agent: opts.agent.clone(),
                turn: turn.clone(),
            };
            self.append(parent, &[started]).await?;
        }
        let created = SessionEvent::SessionCreated {
            key,
            agent: opts.agent,
            model: opts.model,
            parent: opts.parent,
            cwd,
            cwd_is_default,
        };
        let stored = self.store.append(&id, vec![created.to_new()]).await;
        let stored = stored.map_err(internal)?;
        let at = stored[0].at;
        let made = Session::new(id.clone(), at, created);
        let (key, session) = made.expect("the event is `SessionCreated`");
        session.data().last_seq = stored[0].seq;
        {
            let mut state = self.state();
            state.keys.insert(key, id.clone());
            state.sessions.insert(id.clone(), Arc::new(session));
        }
        self.changed(&id);
        Ok(id)
    }

    async fn start(
        self: Arc<Self>,
        session: Arc<Session>,
        input: UserInput,
        key: RequestKey,
    ) -> Result<TurnId> {
        let log = session.log.lock().await;
        let known = session.data().prompts.get(&key).cloned();
        if let Some((turn, seq)) = known {
            let read = self.store.read(&session.id, seq - 1, 1).await;
            let first = read.map_err(internal)?.into_iter().next();
            let same = matches!(
                first.and_then(decode),
                Some(SessionEvent::UserMessage { input: before }) if before == input
            );
            return if same {
                Ok(turn)
            } else {
                Err(AgentError::KeyConflict)
            };
        }

        // A turn of a child ends at the latest with the turn that opened it.
        let cancel = match &session.parent {
            Some(parent) => {
                let token = self.session(&parent.session)?.token_of(&parent.turn);
                token.ok_or(AgentError::SessionClosed)?.child_token()
            }
            None => self.ctx.stop_token(),
        };
        {
            let data = session.data();
            if data.running.is_some() {
                return Err(AgentError::SessionBusy);
            }
            if data.open_turn.is_some() {
                let why = "an earlier turn of this session could not be ended, see the log";
                return Err(internal(why));
            }
        }
        let agent = self.agent(&session.agent);
        let turn = Turn {
            id: TurnId::random(),
            session: session.clone(),
            agent: agent.ok_or_else(|| AgentError::AgentUnavailable(session.agent.clone()))?,
            model: self.model(&session).ok_or(AgentError::NoModel)?,
            cancel: cancel.clone(),
        };
        session.data().running = Some(Running {
            turn: turn.id.clone(),
            cancel: cancel.clone(),
            reason: None,
        });
        session.busy.send_replace(true);
        let not_started = || {
            session.data().running = None;
            session.busy.send_replace(false);
            self.changed(&session.id);
        };
        // The turn above cancels first and then waits for the children that run. So
        // either it sees this one, or this sees that it is cancelled.
        if cancel.is_cancelled() {
            not_started();
            return Err(match session.parent {
                Some(_) => AgentError::SessionClosed,
                None => internal("the agent plugin is stopping"),
            });
        }
        let id = turn.id.clone();
        self.state().turns.insert(id.clone(), session.id.clone());
        let events = [
            SessionEvent::UserMessage { input },
            SessionEvent::TurnStarted {
                turn: id.clone(),
                key,
            },
        ];
        if let Err(error) = self.append(&session, &events).await {
            self.state().turns.remove(&id);
            not_started();
            return Err(error);
        }
        drop(log);
        // When the plugin is stopping, the next start writes the end of the turn.
        let service = self.clone();
        let started = self.ctx.spawn(async move { service.run(turn).await });
        started.map_err(internal)?;
        Ok(id)
    }

    async fn change_model(
        self: Arc<Self>,
        session: Arc<Session>,
        model: Option<ModelId>,
    ) -> Result<()> {
        let _log = session.log.lock().await;
        {
            let data = session.data();
            if data.running.is_some() {
                return Err(AgentError::SessionBusy);
            }
            if data.model == model {
                return Ok(());
            }
        }
        let changed = SessionEvent::ModelChanged { model };
        self.append(&session, &[changed]).await?;
        Ok(())
    }

    async fn answer(
        self: Arc<Self>,
        session: Arc<Session>,
        approval: ApprovalId,
        answer: Answer,
    ) -> Result<()> {
        let _log = session.log.lock().await;
        match session.data().approvals.get(&approval) {
            None => return Err(not_found("approval request")),
            Some(ApprovalState::Resolved(before)) if *before == answer => return Ok(()),
            Some(ApprovalState::Resolved(before)) => {
                return Err(AgentError::AlreadyResolved(before.clone()));
            }
            Some(ApprovalState::Waiting(_)) => {}
        }
        // This also wakes up who asked.
        let resolved = SessionEvent::ApprovalResolved { approval, answer };
        self.append(&session, &[resolved]).await?;
        Ok(())
    }

    async fn ask(self: Arc<Self>, request: ApprovalRequest) -> Result<oneshot::Receiver<Answer>> {
        let session = self.session(&request.session)?;
        let _log = session.log.lock().await;
        // The end of the turn needs the same lock, so no request can follow it.
        if session.token_of(&request.turn).is_none() {
            return Err(not_found("running turn"));
        }
        let approval = ApprovalId::random();
        let requested = SessionEvent::ApprovalRequested {
            approval: approval.clone(),
            turn: request.turn,
            call: request.call,
            parent: request.parent,
        };
        self.append(&session, &[requested]).await?;
        let (send, answer) = oneshot::channel();
        let waiting = ApprovalState::Waiting(send);
        session.data().approvals.insert(approval, waiting);
        self.changed(&session.id);
        Ok(answer)
    }
}

fn invalid(path: &Path, why: impl std::fmt::Display) -> AgentError {
    AgentError::InvalidCwd(format!("{}: {why}", path.display()))
}

/// The Services. A request needs a task that owns the service, so this holds an `Arc`.
#[derive(Clone)]
pub struct Handle(pub Arc<Service>);

impl Deref for Handle {
    type Target = Arc<Service>;

    fn deref(&self) -> &Arc<Service> {
        &self.0
    }
}

#[async_trait]
impl AgentService for Handle {
    async fn list_agents(&self) -> Result<Vec<AgentInfo>> {
        Ok(AgentRegistry::list(self))
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>> {
        Ok(self.llm.models().await)
    }

    async fn create_session(&self, opts: SessionOpts, key: RequestKey) -> Result<SessionId> {
        self.detached(self.0.clone().create(opts, key)).await
    }

    async fn list_directories(&self, path: Option<PathBuf>) -> Result<Listing> {
        let service = self.0.clone();
        let list = move || service.list(path.as_deref());
        // A slow disk must not stop the other tasks.
        let listing = tokio::task::spawn_blocking(list).await;
        listing.map_err(internal)?
    }

    async fn list_sessions(&self, after: Option<SessionCursor>, limit: u32) -> Result<SessionPage> {
        let mut all: Vec<_> = self.sessions().iter().map(|s| self.info(s)).collect();
        let place = |info: &SessionInfo| (info.updated_at, info.id.clone());
        if let Some(after) = after {
            let after = (after.updated_at, after.id);
            all.retain(|info| place(info) < after);
        }
        all.sort_by_key(|info| std::cmp::Reverse(place(info)));
        let limit = limit.clamp(1, MAX_PAGE) as usize;
        let more = all.len() > limit;
        all.truncate(limit);
        let next = all.last().filter(|_| more).map(|info| SessionCursor {
            updated_at: info.updated_at,
            id: info.id.clone(),
        });
        Ok(SessionPage {
            sessions: all,
            next,
        })
    }

    async fn watch_sessions(&self) -> Result<SessionListStream> {
        Ok(follow::sessions(self.0.clone()))
    }

    async fn set_model(&self, session: SessionId, model: Option<ModelId>) -> Result<()> {
        let session = self.find(&session).await?;
        self.detached(self.0.clone().change_model(session, model))
            .await
    }

    async fn prompt(
        &self,
        session: SessionId,
        input: UserInput,
        key: RequestKey,
    ) -> Result<TurnId> {
        if input.text.len() > MAX_INPUT_BYTES {
            return Err(AgentError::TooLarge);
        }
        let session = self.find(&session).await?;
        self.detached(self.0.clone().start(session, input, key))
            .await
    }

    async fn cancel(&self, turn: TurnId) -> Result<()> {
        let session = self.state().turns.get(&turn).cloned();
        let session = self.session(&session.ok_or_else(|| not_found("turn"))?)?;
        let mut data = session.data();
        if let Some(running) = data.running.as_mut().filter(|r| r.turn == turn) {
            let reason = || "cancelled by the user".to_string();
            running.reason.get_or_insert_with(reason);
            running.cancel.cancel();
        }
        Ok(())
    }

    async fn respond(
        &self,
        session: SessionId,
        approval: ApprovalId,
        answer: Answer,
    ) -> Result<()> {
        let session = self.find(&session).await?;
        self.detached(self.0.clone().answer(session, approval, answer))
            .await
    }

    async fn subscribe(&self, session: SessionId, after: Option<Seq>) -> Result<EventStream> {
        let session = self.find(&session).await?;
        let after = after.unwrap_or(0);
        let is_ahead = || after > session.data().last_seq;
        if is_ahead() {
            // An event can be read a moment before `last_seq` counts it. The write that
            // it came with holds this lock until then.
            let _log = session.log.lock().await;
            if is_ahead() {
                return Err(AgentError::CursorAhead);
            }
        }
        Ok(follow::events(self, session, after))
    }
}

impl AgentRegistry for Handle {
    fn register(&self, ctx: &Context, def: AgentDef) -> Result<(), RegisterError> {
        let id = def.id.clone();
        let agent = Agent {
            def: Arc::new(def),
            // The running turns of its sessions watch this token.
            gone: ctx.cancel_token(),
        };
        {
            let mut state = self.state();
            if state.agents.contains_key(&id) {
                return Err(RegisterError::Duplicate(id));
            }
            state.agents.insert(id.clone(), agent);
        }
        self.agent_changed(&id);
        let service = self.0.clone();
        let undo = {
            let id = id.clone();
            async move {
                service.state().agents.remove(&id);
                service.agent_changed(&id);
            }
        };
        ctx.effect(undo).map_err(|error| {
            self.state().agents.remove(&id);
            error.into()
        })
    }

    fn list(&self) -> Vec<AgentInfo> {
        let state = self.state();
        let info = |agent: &Agent| AgentInfo {
            id: agent.def.id.clone(),
            description: agent.def.description.clone(),
            model: agent.def.model.clone(),
        };
        state.agents.values().map(info).collect()
    }
}

impl Service {
    /// The model of these sessions can be a different one now.
    fn agent_changed(&self, agent: &AgentId) {
        for session in self.sessions() {
            if session.agent == *agent {
                self.changed(&session.id);
            }
        }
    }
}

#[async_trait]
impl Approvals for Handle {
    async fn request(&self, request: ApprovalRequest) -> Result<Answer> {
        let answer = self.detached(self.0.clone().ask(request)).await?;
        let ended = |_| internal("the turn ended before there was an answer");
        answer.await.map_err(ended)
    }
}
