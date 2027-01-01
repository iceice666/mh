use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use contract_agent::{
    AgentDef, AgentError, AgentId, AgentInfo, AgentRegistry, AgentService, Answer, ApprovalId,
    ApprovalRequest, Approvals, Effort, EventStream, ForkPoint, Listing, MAX_HITS, MAX_INPUT_BYTES,
    MAX_NAMES, MAX_PAGE, MAX_QUEUE, MAX_SEARCH_BYTES, MAX_TITLE, Mode, ModelId, ModelInfo, Outcome,
    Prompted, ProviderId, ProviderInfo, Question, QuestionId, Questions, QueueKind, QueuedId,
    RegisterError, Remember, RenamedBy, Reply, RequestKey, Result, RoleInfo, RoleProblem, RoleTool,
    Roles, RuleId, RuleScope, SearchCursor, SearchHit, SearchPage, Secret, Seq, SessionCursor,
    SessionEvent, SessionId, SessionInfo, SessionListStream, SessionOpts, SessionPage, Speaker,
    StoredRule, ToolCx, TurnId, UnqueueReason, UserInput, WhenBusy,
};
use contract_llm::{Llm, LlmErrorKind};
use contract_session::{Found, SessionStore};
use contract_tools::{Policy, ToolFilter, ToolRegistry};
use mh_core::{CancellationToken, Context, async_trait};
use tokio::sync::{broadcast, oneshot};

use crate::follow;
use crate::roles;
use crate::rules::Rules;
use crate::session::{ApprovalState, QuestionState, Running, Session, decode, from_home};
use crate::turn::{Turn, read_log};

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
    /// What the user allowed for whole directories.
    pub rules: Arc<Rules>,
    /// For summaries and titles. `None` uses the model of the session.
    pub small_model: tokio::sync::watch::Receiver<Option<ModelId>>,
    activity: Arc<tokio::sync::RwLock<()>>,
    default_cwd: Option<PathBuf>,
    /// The config directory, which has the roles in `agents/`.
    config: PathBuf,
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
        config: PathBuf,
        data_dir: PathBuf,
        small_model: tokio::sync::watch::Receiver<Option<ModelId>>,
        activity: Arc<tokio::sync::RwLock<()>>,
        gone: CancellationToken,
    ) -> anyhow::Result<Arc<Self>> {
        let store = ctx.require::<dyn SessionStore>()?;
        let rules = tokio::task::spawn_blocking(move || Rules::load(&data_dir)).await??;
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
        // Not the messages: they are most of the log.
        let kinds = [
            SessionEvent::TURN_STARTED,
            SessionEvent::MODEL_CHANGED,
            SessionEvent::MODE_CHANGED,
            SessionEvent::SESSION_RENAMED,
            SessionEvent::SESSION_ARCHIVED,
            SessionEvent::INPUT_QUEUED,
            SessionEvent::INPUT_UNQUEUED,
            SessionEvent::APPROVAL_RESOLVED,
            SessionEvent::QUESTION_ANSWERED,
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
        // A session of a role that the user wrote in a file gets its definition back.
        // A definition that a plugin registers with the same id wins over it, when it
        // comes.
        let global = roles::map_of(&config.join(roles::DIR));
        let mut projects: HashMap<PathBuf, BTreeMap<AgentId, RoleInfo>> = HashMap::new();
        for session in state.sessions.values() {
            let root = roles::project_root(&session.cwd);
            let of_project = projects
                .entry(root.clone())
                .or_insert_with(|| roles::map_of(&root.join(roles::PROJECT_DIR)));
            let found = of_project
                .get(&session.agent)
                .or_else(|| global.get(&session.agent));
            if let Some(role) = found {
                let _ = session.role.set(Arc::new(roles::def(role)));
            }
        }
        // The inputs that went into a turn are named only by messages.
        for session in state.sessions.values() {
            let Some(first) = session.data().settle_queue() else {
                continue;
            };
            for (_, event) in read_log(&*store, &session.id, first).await? {
                if let SessionEvent::UserMessage {
                    queued: Some(queued),
                    ..
                } = event
                {
                    session.data().settle(&queued);
                }
            }
        }
        Ok(Arc::new(Self {
            llm: ctx.require::<dyn Llm>()?,
            tools: ctx.require::<dyn ToolRegistry>()?,
            ctx: ctx.clone(),
            store,
            gone,
            changes: broadcast::Sender::new(LIST_CAPACITY),
            rules: Arc::new(rules),
            small_model,
            activity,
            default_cwd,
            config,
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

    pub fn agent(&self, id: &AgentId) -> Option<Agent> {
        let agent = self.state().agents.get(id).cloned();
        agent.filter(|agent| !agent.gone.is_cancelled())
    }

    /// The definition that a session works with: the one that a plugin registered,
    /// else the role that the user wrote in a file.
    pub fn agent_of(&self, session: &Session) -> Option<Agent> {
        if let Some(agent) = self.agent(&session.agent) {
            return Some(agent);
        }
        let def = session.role.get()?.clone();
        Some(Agent {
            def,
            gone: self.gone.clone(),
        })
    }

    /// The definition for `id` in `cwd`, from a plugin or from a file.
    fn resolve_agent(&self, id: &AgentId, cwd: &Path) -> Option<Agent> {
        if let Some(agent) = self.agent(id) {
            return Some(agent);
        }
        let role = roles::resolve(&self.config, id, cwd)?;
        Some(Agent {
            def: Arc::new(roles::def(&role)),
            gone: self.gone.clone(),
        })
    }

    /// The model that the next turn of the session uses.
    pub fn model(&self, session: &Session) -> Option<ModelId> {
        let own = session.data().model.clone();
        let of_agent = || self.agent_of(session)?.def.model.clone();
        // A task goes on with the model of the session that gave it, when neither the
        // task nor its agent names one.
        let above = || {
            let parent = self.session(&session.parent.as_ref()?.session).ok()?;
            self.model(&parent)
        };
        own.or_else(of_agent)
            .or_else(above)
            .or_else(|| self.llm.default_model())
    }

    /// The model of a session with an agent definition, when the session names none.
    fn model_with(&self, def: Option<&AgentDef>, own: Option<ModelId>) -> Option<ModelId> {
        own.or_else(|| def?.model.clone())
            .or_else(|| self.llm.default_model())
    }

    /// The session that the user made, for a child session at any depth. `None` for
    /// one that has no parent.
    fn root(&self, session: &Session) -> Option<Arc<Session>> {
        let above = |parent: &Arc<Session>| {
            let next = parent.parent.as_ref()?;
            self.session(&next.session).ok()
        };
        let first = self.session(&session.parent.as_ref()?.session).ok();
        std::iter::successors(first, above).last()
    }

    /// The session with all sessions below it. The deepest come first.
    fn family(&self, session: &Arc<Session>) -> Vec<Arc<Session>> {
        let mut family: Vec<_> = self.sessions();
        let is_below =
            |other: &Arc<Session>| self.root(other).is_some_and(|root| root.id == session.id);
        family.retain(|other| other.id == session.id || is_below(other));
        family.sort_by_key(|other| std::cmp::Reverse(self.depth(other)));
        family
    }

    pub fn info(&self, session: &Session) -> SessionInfo {
        let model = self.model(session);
        // A child session is archived with the session that the user sees.
        let archived_above = self.root(session).map(|root| root.data().archived);
        let data = session.data();
        SessionInfo {
            id: session.id.clone(),
            agent: session.agent.clone(),
            model,
            parent: session.parent.clone(),
            cwd: session.cwd.clone(),
            project: session.project.clone(),
            title: data.shown_title(),
            state: data.state(),
            last_seq: data.last_seq,
            updated_at: data.updated_at,
            archived: archived_above.unwrap_or(data.archived),
            effort: data.effort.clone(),
            mode: data.mode,
            outcome: data.last_outcome.as_ref().map(Outcome::from),
            active_at: data.active_at,
        }
    }

    /// What the user allows a call of this session, at the moment of the question.
    pub fn policy(&self, session: &Arc<Session>) -> Policy {
        let (rules, session) = (self.rules.clone(), session.clone());
        Policy::new(move || {
            let (mode, mut allowed) = {
                let data = session.data();
                (data.mode, data.rules.clone())
            };
            allowed.extend(rules.of(&session.project));
            (mode, allowed.into())
        })
    }

    /// The input with the kind of each picture as its bytes show it. A picture that the
    /// model of the session does not take is refused here, before anything is written:
    /// a provider can fail for it, or answer with nothing and without a word.
    async fn with_pictures(&self, session: &Session, mut input: UserInput) -> Result<UserInput> {
        if input.images.is_empty() {
            return Ok(input);
        }
        let model = self.model(session).ok_or(AgentError::NoModel)?;
        let models = self.llm.models().await;
        let taken = models.into_iter().find(|listed| listed.id == model);
        let Some(taken) = taken.and_then(|listed| listed.images) else {
            let why = format!("picture support is unknown for the model {model}");
            return Err(AgentError::NoImages(why));
        };
        if taken.is_empty() {
            let why = format!("the model {model} does not take pictures");
            return Err(AgentError::NoImages(why));
        }
        for image in &mut input.images {
            let Some(kind) = image.kind() else {
                let why = "a picture is not a PNG, JPEG, GIF or WebP file";
                return Err(AgentError::NoImages(why.to_string()));
            };
            if !taken.iter().any(|listed| listed == kind) {
                let why = format!("the model {model} does not take pictures of the kind {kind}");
                return Err(AgentError::NoImages(why));
            }
            image.media_type = kind.to_string();
        }
        Ok(input)
    }

    /// A level that the list of the model does not have is refused here. A provider
    /// can do something else with it without a word.
    async fn check_effort(&self, model: Option<ModelId>, effort: Option<&Effort>) -> Result<()> {
        let Some(effort) = effort else {
            return Ok(());
        };
        let listed = match model {
            Some(model) => self.llm.models().await.into_iter().find(|m| m.id == model),
            None => None,
        };
        match listed.is_some_and(|model| model.efforts.contains(effort)) {
            true => Ok(()),
            false => Err(AgentError::InvalidEffort(effort.clone())),
        }
    }

    /// The token of a new turn of this session. A turn of a child ends at the latest
    /// with the turn that opened it.
    pub fn token_for(&self, session: &Session) -> Result<CancellationToken> {
        match &session.parent {
            Some(parent) => {
                let token = self.session(&parent.session)?.token_of(&parent.turn);
                Ok(token.ok_or(AgentError::SessionClosed)?.child_token())
            }
            None => Ok(self.ctx.stop_token()),
        }
    }

    pub fn changed(&self, session: &SessionId) {
        // An error means that nobody watches.
        let _ = self.changes.send(session.clone());
    }

    /// Writes a batch. The caller holds `session.log`, and it must be in a task of this
    /// plugin: a write whose future is dropped can still happen.
    pub async fn append(&self, session: &Session, events: &[SessionEvent]) -> Result<Seq> {
        if session.deleted.is_cancelled() {
            return Err(not_found("session"));
        }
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
        let cwd_is_default = opts.cwd.is_none();
        let cwd = self.directory(opts.cwd.as_deref())?;
        // A role of a project is only for the sessions of that project.
        let registered = self.agent(&opts.agent);
        let file_def = match registered {
            Some(_) => None,
            None => roles::resolve(&self.config, &opts.agent, &cwd)
                .map(|role| Arc::new(roles::def(&role))),
        };
        let def = match (registered, &file_def) {
            (Some(agent), _) => agent.def,
            (None, Some(def)) => def.clone(),
            (None, None) => return Err(AgentError::AgentUnavailable(opts.agent)),
        };
        let model = self.model_with(Some(&def), opts.model.clone());
        self.check_effort(model, opts.effort.as_ref()).await?;
        let project = match &opts.project {
            Some(project) => Some(self.directory(Some(project))?),
            None => None,
        };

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
            effort: opts.effort,
            mode: opts.mode,
            project,
            forked_from: None,
        };
        let stored = self.store.append(&id, vec![created.to_new()]).await;
        let stored = stored.map_err(internal)?;
        let at = stored[0].at;
        let made = Session::new(id.clone(), at, created);
        let (key, session) = made.expect("the event is `SessionCreated`");
        session.data().last_seq = stored[0].seq;
        if let Some(def) = file_def {
            let _ = session.role.set(def);
        }
        {
            let mut state = self.state();
            state.keys.insert(key, id.clone());
            state.sessions.insert(id.clone(), Arc::new(session));
        }
        self.changed(&id);
        Ok(id)
    }

    /// Makes a session with a copy of the events of `source` up to `at`.
    async fn fork(
        self: Arc<Self>,
        source: Arc<Session>,
        at: Seq,
        key: RequestKey,
    ) -> Result<SessionId> {
        let _creating = self.creating.lock().await;
        let point = ForkPoint {
            session: source.id.clone(),
            seq: at,
        };
        // Not in the `if`: the lock of the state would be held in its block.
        let known = self.state().keys.get(&key).cloned();
        if let Some(id) = known {
            let same = self.session(&id)?.forked_from.as_ref() == Some(&point);
            return if same {
                Ok(id)
            } else {
                Err(AgentError::KeyConflict)
            };
        }
        // A task belongs to the turn that gave it. It has no life of its own.
        if source.parent.is_some() {
            return Err(AgentError::SessionClosed);
        }
        // What is in the log does not change, so nothing has to be locked for this.
        let mut events = read_log(&*self.store, &source.id, 0).await?;
        events.retain(|(seq, _)| *seq <= at);
        let ends_a_turn = matches!(
            events.last(),
            Some((seq, SessionEvent::TurnEnded { .. })) if *seq == at
        );
        if !ends_a_turn {
            let why = "a session can be copied only at the end of a turn";
            return Err(AgentError::InvalidFork(why.to_string()));
        }
        let mut events = events.into_iter();
        let Some((
            _,
            SessionEvent::SessionCreated {
                key: _,
                parent: _,
                forked_from: _,
                agent,
                model,
                cwd,
                cwd_is_default,
                effort,
                mode,
                project,
            },
        )) = events.next()
        else {
            return Err(internal("the log does not begin with the session"));
        };
        let registered = self.agent(&agent);
        let file_def = match registered {
            Some(_) => None,
            None => {
                roles::resolve(&self.config, &agent, &cwd).map(|role| Arc::new(roles::def(&role)))
            }
        };
        if registered.is_none() && file_def.is_none() {
            return Err(AgentError::AgentUnavailable(agent));
        }
        // The copy starts like the first session started. The events that changed
        // its model or its mode later are copied too, and do the same again.
        let created = SessionEvent::SessionCreated {
            key,
            agent,
            model,
            parent: None,
            cwd,
            cwd_is_default,
            effort,
            mode,
            project,
            forked_from: Some(point),
        };
        let mut copies = vec![created.clone()];
        // The events get new numbers. A summary names the number of an event.
        let mut numbers: HashMap<Seq, Seq> = HashMap::new();
        for (seq, event) in events {
            let copy = match event {
                // An input that waited is not copied, and neither is the word that
                // an input came from the queue. The copy is not archived.
                SessionEvent::InputQueued { .. }
                | SessionEvent::InputUnqueued { .. }
                | SessionEvent::SessionArchived { .. } => continue,
                SessionEvent::UserMessage { input, .. } => SessionEvent::UserMessage {
                    input,
                    queued: None,
                },
                SessionEvent::Compacted { summary, covers } => match numbers.get(&covers) {
                    Some(covers) => SessionEvent::Compacted {
                        summary,
                        covers: *covers,
                    },
                    None => continue,
                },
                other => other,
            };
            copies.push(copy);
            numbers.insert(seq, copies.len() as Seq);
        }
        let id = SessionId::random();
        let new: Vec<_> = copies.iter().map(SessionEvent::to_new).collect();
        let stored = self.store.append(&id, new).await.map_err(internal)?;
        let made = Session::new(id.clone(), stored[0].at, created);
        let (key, session) = made.expect("the event is `SessionCreated`");
        if let Some(def) = file_def {
            let _ = session.role.set(def);
        }
        {
            let mut data = session.data();
            for (stored, event) in stored.iter().zip(&copies).skip(1) {
                data.apply(stored.seq, stored.at, event);
            }
            if let Some(last) = stored.last() {
                (data.last_seq, data.updated_at) = (last.seq, last.at);
            }
        }
        {
            let mut state = self.state();
            state.keys.insert(key, id.clone());
            state.sessions.insert(id.clone(), Arc::new(session));
        }
        self.changed(&id);
        Ok(id)
    }

    /// What became of an earlier `prompt` with this key. `None` for a new key.
    async fn prompted(
        &self,
        session: &Session,
        input: &UserInput,
        key: &RequestKey,
    ) -> Result<Option<Prompted>> {
        enum Known {
            InTurn(TurnId, Seq),
            Waits(QueuedId, bool),
            Returned,
            Steered(QueuedId, Seq),
        }
        let known = {
            let data = session.data();
            let waits = data.queue.iter().find(|waiting| waiting.key == *key);
            if let Some((turn, seq)) = data.prompts.get(key) {
                Known::InTurn(turn.clone(), *seq)
            } else if let Some(waiting) = waits {
                Known::Waits(waiting.id.clone(), waiting.input == *input)
            } else if data.returned.contains_key(key) {
                Known::Returned
            } else if let Some((queued, seq)) = data.steered.get(key) {
                Known::Steered(queued.clone(), *seq)
            } else {
                return Ok(None);
            }
        };
        let same = |turn: TurnId, before: &UserInput| match before == input {
            true => Ok(Some(Prompted::Turn(turn))),
            false => Err(AgentError::KeyConflict),
        };
        match known {
            Known::InTurn(turn, seq) => {
                let read = self.store.read(&session.id, seq - 1, 1).await;
                let first = read.map_err(internal)?.into_iter().next();
                match first.and_then(decode) {
                    Some(SessionEvent::UserMessage { input: before, .. }) => same(turn, &before),
                    _ => Err(AgentError::KeyConflict),
                }
            }
            Known::Waits(queued, true) => Ok(Some(Prompted::Queued(queued))),
            Known::Waits(_, false) => Err(AgentError::KeyConflict),
            Known::Returned => Err(AgentError::Unqueued),
            // It went into a turn before this process started. The log says which one:
            // the turn that ends after the message.
            Known::Steered(queued, seq) => {
                let mut events = read_log(&*self.store, &session.id, seq).await?.into_iter();
                let message = events.find_map(|(seq, event)| match event {
                    SessionEvent::UserMessage {
                        input,
                        queued: Some(id),
                    } if id == queued => Some((seq, input)),
                    _ => None,
                });
                let (seq, before) = message.ok_or_else(|| internal("the log lost an input"))?;
                let ended = events.find_map(|(_, event)| match event {
                    SessionEvent::TurnEnded { turn, .. } => Some(turn),
                    _ => None,
                });
                let open = || session.data().open_turn.clone().map(|(turn, _)| turn);
                let turn = ended.or_else(open);
                let turn = turn.ok_or_else(|| internal("the log lost the turn of an input"))?;
                let mut data = session.data();
                data.steered.remove(key);
                data.prompts.insert(key.clone(), (turn.clone(), seq));
                drop(data);
                same(turn, &before)
            }
        }
    }

    async fn start(
        self: Arc<Self>,
        session: Arc<Session>,
        input: UserInput,
        key: RequestKey,
        busy: WhenBusy,
    ) -> Result<Prompted> {
        let activity = self
            .activity
            .clone()
            .try_read_owned()
            .map_err(|_| internal("profile is reloading"))?;
        let log = session.log.lock().await;
        if let Some(prompted) = self.prompted(&session, &input, &key).await? {
            return Ok(prompted);
        }

        let (is_running, waiting) = {
            let data = session.data();
            (data.running.is_some(), data.queue.len())
        };
        if is_running {
            let how = match busy {
                WhenBusy::Reject => return Err(AgentError::SessionBusy),
                WhenBusy::Queue => QueueKind::Queue,
                WhenBusy::Steer => QueueKind::Steer,
            };
            if waiting >= MAX_QUEUE {
                return Err(AgentError::QueueFull);
            }
            let queued = QueuedId::random();
            let event = SessionEvent::InputQueued {
                queued: queued.clone(),
                input,
                key,
                how,
            };
            self.append(&session, &[event]).await?;
            return Ok(Prompted::Queued(queued));
        }
        if session.data().open_turn.is_some() {
            let why = "an earlier turn of this session could not be ended, see the log";
            return Err(internal(why));
        }

        let cancel = self.token_for(&session)?;
        let agent = self.agent_of(&session);
        let turn = Turn {
            id: TurnId::random(),
            session: session.clone(),
            agent: agent.ok_or_else(|| AgentError::AgentUnavailable(session.agent.clone()))?,
            model: self.model(&session).ok_or(AgentError::NoModel)?,
            effort: session.data().effort.clone(),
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
            SessionEvent::UserMessage {
                input,
                queued: None,
            },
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
        let started = self.ctx.spawn(async move {
            let _lease = activity;
            service.run(turn).await
        });
        started.map_err(internal)?;
        Ok(Prompted::Turn(id))
    }

    /// The turn that the oldest input in the queue starts, with the events that start
    /// it. `None` when nothing waits or no turn can start now.
    pub fn next_turn(&self, session: &Arc<Session>) -> Option<(Turn, [SessionEvent; 2])> {
        let waiting = session.data().queue.first().cloned()?;
        let cancel = self.token_for(session).ok()?;
        if cancel.is_cancelled() {
            return None;
        }
        let turn = Turn {
            id: TurnId::random(),
            session: session.clone(),
            agent: self.agent_of(session)?,
            model: self.model(session)?,
            effort: session.data().effort.clone(),
            cancel,
        };
        let events = [
            SessionEvent::UserMessage {
                input: waiting.input,
                queued: Some(waiting.id),
            },
            SessionEvent::TurnStarted {
                turn: turn.id.clone(),
                key: waiting.key,
            },
        ];
        Some((turn, events))
    }

    /// A turn is in the log and runs from now on.
    pub fn turn_started(&self, turn: &Turn) {
        let session = &turn.session;
        let mut state = self.state();
        state.turns.insert(turn.id.clone(), session.id.clone());
        drop(state);
        session.data().running = Some(Running {
            turn: turn.id.clone(),
            cancel: turn.cancel.clone(),
            reason: None,
        });
    }

    async fn take_back(self: Arc<Self>, session: Arc<Session>, queued: QueuedId) -> Result<()> {
        let _log = session.log.lock().await;
        if !session.data().queue.iter().any(|w| w.id == queued) {
            return Ok(());
        }
        let event = SessionEvent::InputUnqueued {
            queued,
            reason: UnqueueReason::User,
        };
        self.append(&session, &[event]).await?;
        Ok(())
    }

    async fn rename(self: Arc<Self>, session: Arc<Session>, title: Option<String>) -> Result<()> {
        let title = title.as_deref().map(valid_title).transpose()?;
        let _log = session.log.lock().await;
        let before = session.data().name.clone();
        let is_same = match (&before, &title) {
            (None, None) => true,
            (Some((before, RenamedBy::User)), Some(title)) => before == title,
            _ => false,
        };
        if is_same {
            return Ok(());
        }
        let event = SessionEvent::SessionRenamed {
            title,
            by: RenamedBy::User,
        };
        self.append(&session, &[event]).await?;
        Ok(())
    }

    async fn archive(self: Arc<Self>, session: Arc<Session>, archived: bool) -> Result<()> {
        if session.parent.is_some() {
            return Err(AgentError::SessionClosed);
        }
        let _log = session.log.lock().await;
        if session.data().archived == archived {
            return Ok(());
        }
        let event = SessionEvent::SessionArchived { archived };
        self.append(&session, &[event]).await?;
        // The sessions below it follow.
        for other in self.family(&session) {
            self.changed(&other.id);
        }
        Ok(())
    }

    async fn change_mode(self: Arc<Self>, session: Arc<Session>, mode: Mode) -> Result<()> {
        let _log = session.log.lock().await;
        if session.data().mode == mode {
            return Ok(());
        }
        self.append(&session, &[SessionEvent::ModeChanged { mode }])
            .await?;
        Ok(())
    }

    async fn delete(self: Arc<Self>, id: SessionId) -> Result<()> {
        // No child session is made in the meantime.
        let _creating = self.creating.lock().await;
        let Ok(session) = self.session(&id) else {
            return Ok(());
        };
        if session.parent.is_some() {
            return Err(AgentError::SessionClosed);
        }
        let family = self.family(&session);
        let mut logs = Vec::new();
        for member in &family {
            logs.push(member.log.lock().await);
        }
        let is_busy = |member: &Arc<Session>| {
            let data = member.data();
            data.running.is_some() || data.open_turn.is_some()
        };
        if family.iter().any(is_busy) {
            return Err(AgentError::SessionBusy);
        }
        // The session itself is the last one. So when this stops in the middle, the
        // user still sees it and can delete it again.
        for member in &family {
            self.store.delete(&member.id).await.map_err(internal)?;
            member.deleted.cancel();
            {
                let mut state = self.state();
                state.sessions.remove(&member.id);
                state.keys.retain(|_, session| *session != member.id);
                state.turns.retain(|_, session| *session != member.id);
            }
            self.tools.forget(&member.id).await;
            self.ctx
                .emit(contract_tools::SessionDeleted {
                    session: member.id.clone(),
                })
                .await;
            self.changed(&member.id);
        }
        Ok(())
    }

    async fn change_model(
        self: Arc<Self>,
        session: Arc<Session>,
        model: Option<ModelId>,
        effort: Option<Effort>,
    ) -> Result<()> {
        let _log = session.log.lock().await;
        {
            let data = session.data();
            if data.running.is_some() {
                return Err(AgentError::SessionBusy);
            }
            if data.model == model && data.effort == effort {
                return Ok(());
            }
        }
        let def = self.agent_of(&session).map(|agent| agent.def);
        let used = self.model_with(def.as_deref(), model.clone());
        self.check_effort(used, effort.as_ref()).await?;
        let changed = SessionEvent::ModelChanged { model, effort };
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
            Some(ApprovalState::Waiting { offers, .. }) => match &answer {
                Answer::Approve {
                    remember: Some(remember),
                } if !offers.contains(&remember.rule) => {
                    let why = "the request does not offer this rule";
                    return Err(AgentError::InvalidAnswer(why.to_string()));
                }
                Answer::Reject { note: Some(note) } if note.len() > MAX_INPUT_BYTES => {
                    return Err(AgentError::TooLarge);
                }
                _ => {}
            },
        }
        let for_directory = match &answer {
            Answer::Approve {
                remember:
                    Some(Remember {
                        rule,
                        scope: RuleScope::Directory,
                    }),
            } => Some(rule.clone()),
            _ => None,
        };
        // This also wakes up who asked, and the rule counts for this session from now.
        let resolved = SessionEvent::ApprovalResolved { approval, answer };
        self.append(&session, &[resolved]).await?;
        if let Some(rule) = for_directory {
            let (rules, dir) = (self.rules.clone(), session.project.clone());
            let added = tokio::task::spawn_blocking(move || rules.add(&dir, rule)).await;
            if let Err(error) = added.map_err(std::io::Error::other).and_then(|added| added) {
                // The answer is in the log, so the call runs. Only later sessions ask
                // again.
                tracing::error!(session = %session.id, %error, "cannot keep a rule");
            }
        }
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
            offers: request.offers.clone(),
        };
        self.append(&session, &[requested]).await?;
        let (send, answer) = oneshot::channel();
        let waiting = ApprovalState::Waiting {
            answer: send,
            offers: request.offers,
        };
        session.data().approvals.insert(approval, waiting);
        self.changed(&session.id);
        Ok(answer)
    }
}

impl Service {
    /// The user asks for a summary in the place of the history.
    async fn compact_now(self: Arc<Self>, session: Arc<Session>) -> Result<()> {
        // No turn can start while the summary is written: it would not be in it.
        let _log = session.log.lock().await;
        if session.data().running.is_some() {
            return Err(AgentError::SessionBusy);
        }
        let model = self.model(&session).ok_or(AgentError::NoModel)?;
        if let Some(compacted) = self.summary(&session, &model).await? {
            self.append(&session, &[compacted]).await?;
            session.data().context = 0;
        }
        Ok(())
    }

    /// Takes the reply of the user to a question.
    async fn reply_to(
        self: Arc<Self>,
        session: Arc<Session>,
        question: QuestionId,
        reply: Reply,
    ) -> Result<()> {
        let _log = session.log.lock().await;
        match session.data().questions.get(&question) {
            None => return Err(not_found("question")),
            Some(QuestionState::Answered(before)) if *before == reply => return Ok(()),
            Some(QuestionState::Answered(before)) => {
                return Err(AgentError::AlreadyAnswered(before.clone()));
            }
            Some(QuestionState::Waiting { ask, .. }) => {
                ask.check(&reply).map_err(AgentError::InvalidAnswer)?;
                if matches!(&reply, Reply::Text(text) if text.len() > MAX_INPUT_BYTES) {
                    return Err(AgentError::TooLarge);
                }
            }
        }
        // This also wakes up the tool that asked.
        let answered = SessionEvent::QuestionAnswered { question, reply };
        self.append(&session, &[answered]).await?;
        Ok(())
    }

    async fn ask_user(
        self: Arc<Self>,
        session: SessionId,
        turn: TurnId,
        ask: Question,
    ) -> Result<oneshot::Receiver<Reply>> {
        let session = self.session(&session)?;
        let _log = session.log.lock().await;
        // The end of the turn needs the same lock, so no question can follow it.
        if session.token_of(&turn).is_none() {
            return Err(not_found("running turn"));
        }
        let question = QuestionId::random();
        let asked = SessionEvent::QuestionAsked {
            question: question.clone(),
            turn,
            ask: ask.clone(),
        };
        self.append(&session, &[asked]).await?;
        let (send, reply) = oneshot::channel();
        let waiting = QuestionState::Waiting { reply: send, ask };
        session.data().questions.insert(question, waiting);
        self.changed(&session.id);
        Ok(reply)
    }
}

fn invalid(path: &Path, why: impl std::fmt::Display) -> AgentError {
    AgentError::InvalidCwd(format!("{}: {why}", path.display()))
}

/// A name for a session: one line that fits a list.
fn valid_title(title: &str) -> Result<String> {
    let title = title.trim();
    let why = if title.is_empty() {
        "it is empty".to_string()
    } else if title.chars().count() > MAX_TITLE {
        format!("it has more than {MAX_TITLE} characters")
    } else if title.contains(char::is_control) {
        "it has a control character".to_string()
    } else {
        return Ok(title.to_string());
    };
    Err(AgentError::InvalidTitle(why))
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
        let default = self.llm.default_model();
        let mut agents = AgentRegistry::list(self);
        for agent in &mut agents {
            if agent.model.is_none() {
                agent.model = default.clone();
            }
        }
        Ok(agents)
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
        let place = |info: &SessionInfo| (info.active_at, info.id.clone());
        if let Some(after) = after {
            let after = (after.active_at, after.id);
            all.retain(|info| place(info) < after);
        }
        all.sort_by_key(|info| std::cmp::Reverse(place(info)));
        let limit = limit.clamp(1, MAX_PAGE) as usize;
        let more = all.len() > limit;
        all.truncate(limit);
        let next = all.last().filter(|_| more).map(|info| SessionCursor {
            active_at: info.active_at,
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

    async fn set_model(
        &self,
        session: SessionId,
        model: Option<ModelId>,
        effort: Option<Effort>,
    ) -> Result<()> {
        let session = self.find(&session).await?;
        self.detached(self.0.clone().change_model(session, model, effort))
            .await
    }

    async fn set_mode(&self, session: SessionId, mode: Mode) -> Result<()> {
        let session = self.find(&session).await?;
        self.detached(self.0.clone().change_mode(session, mode))
            .await
    }

    async fn prompt(
        &self,
        session: SessionId,
        input: UserInput,
        key: RequestKey,
        busy: WhenBusy,
    ) -> Result<Prompted> {
        if input.size() > MAX_INPUT_BYTES {
            return Err(AgentError::TooLarge);
        }
        let session = self.find(&session).await?;
        let input = self.0.with_pictures(&session, input).await?;
        self.detached(self.0.clone().start(session, input, key, busy))
            .await
    }

    async fn unqueue(&self, session: SessionId, queued: QueuedId) -> Result<()> {
        let session = self.find(&session).await?;
        self.detached(self.0.clone().take_back(session, queued))
            .await
    }

    async fn rename_session(&self, session: SessionId, title: Option<String>) -> Result<()> {
        let session = self.find(&session).await?;
        self.detached(self.0.clone().rename(session, title)).await
    }

    async fn set_archived(&self, session: SessionId, archived: bool) -> Result<()> {
        let session = self.find(&session).await?;
        self.detached(self.0.clone().archive(session, archived))
            .await
    }

    async fn delete_session(&self, session: SessionId) -> Result<()> {
        self.detached(self.0.clone().delete(session)).await
    }

    async fn search(
        &self,
        text: String,
        after: Option<SearchCursor>,
        limit: u32,
    ) -> Result<SearchPage> {
        if text.len() > MAX_SEARCH_BYTES {
            return Err(AgentError::TooLarge);
        }
        let limit = limit.clamp(1, MAX_HITS);
        // One more than asked for says whether there is a next page.
        let before = after.map(|cursor| cursor.0);
        let found = self.store.search(&text, before, limit + 1).await;
        let mut found = found.map_err(internal)?;
        let more = found.len() > limit as usize;
        found.truncate(limit as usize);
        let next = found.last().filter(|_| more);
        let next = next.map(|last| SearchCursor(last.place));
        // A log that the agent could not read is no session of it.
        let known: HashSet<SessionId> = self.sessions().iter().map(|s| s.id.clone()).collect();
        let hit = |found: Found| SearchHit {
            by: match found.kind.as_str() {
                SessionEvent::USER_MESSAGE => Speaker::User,
                _ => Speaker::Model,
            },
            session: found.session,
            seq: found.seq,
            at: found.at,
            snippet: found.snippet,
        };
        let hits = found.into_iter().filter(|f| known.contains(&f.session));
        Ok(SearchPage {
            hits: hits.map(hit).collect(),
            next,
        })
    }

    async fn list_rules(&self, dir: Option<PathBuf>) -> Result<Vec<StoredRule>> {
        // The rules have the real path of the directory, like the sessions.
        let dir = dir.map(|dir| {
            let dir = from_home(&dir);
            std::fs::canonicalize(&dir).unwrap_or(dir)
        });
        Ok(self.rules.list(dir.as_deref()))
    }

    async fn remove_rule(&self, rule: RuleId) -> Result<()> {
        let rules = self.rules.clone();
        let removed = tokio::task::spawn_blocking(move || rules.remove(&rule)).await;
        removed.map_err(internal)?.map_err(internal)
    }

    async fn list_roles(&self) -> Result<Roles> {
        let config = self.config.clone();
        let tools = self
            .tools
            .list(&ToolFilter::All)
            .into_iter()
            .map(|tool| RoleTool {
                name: tool.name,
                description: tool.description,
            })
            .collect();
        let read = move || roles::settings(&config, tools);
        let mut listed = tokio::task::spawn_blocking(read)
            .await
            .map_err(internal)?
            .map_err(internal)?;
        let registered: HashSet<AgentId> = {
            let state = self.state();
            state
                .agents
                .values()
                .filter(|agent| !agent.gone.is_cancelled())
                .map(|agent| agent.def.id.clone())
                .collect()
        };
        // A file with the id of an agent that a plugin registered can never be used.
        let mut kept = Vec::new();
        for role in listed.roles {
            match registered.contains(&role.id) {
                true => listed.problems.push(RoleProblem {
                    file: format!("{}.md", role.id),
                    problem: format!("`{}` is an agent that a plugin registered", role.id),
                }),
                false => kept.push(role),
            }
        }
        listed.roles = kept;
        listed.problems.sort_by(|a, b| a.file.cmp(&b.file));
        Ok(listed)
    }

    async fn save_role(&self, role: RoleInfo) -> Result<()> {
        roles::check(&role).map_err(AgentError::InvalidRole)?;
        if self.agent(&role.id).is_some() {
            let why = format!("`{}` is an agent that a plugin registered", role.id);
            return Err(AgentError::InvalidRole(why));
        }
        if let Some(names) = &role.tools {
            let known: HashSet<String> = self
                .tools
                .list(&ToolFilter::All)
                .into_iter()
                .map(|tool| tool.name)
                .collect();
            if let Some(name) = names.iter().find(|name| !known.contains(*name)) {
                let why = format!("there is no tool `{name}`");
                return Err(AgentError::InvalidRole(why));
            }
        }
        let config = self.config.clone();
        let written = tokio::task::spawn_blocking(move || roles::write(&config, &role)).await;
        written.map_err(internal)?.map_err(internal)
    }

    async fn delete_role(&self, id: AgentId) -> Result<()> {
        let config = self.config.clone();
        let removed = tokio::task::spawn_blocking(move || roles::delete(&config, &id)).await;
        removed.map_err(internal)?.map_err(internal)
    }

    async fn list_providers(&self) -> Result<Vec<ProviderInfo>> {
        Ok(self.llm.providers())
    }

    async fn set_api_key(&self, provider: ProviderId, key: Option<Secret>) -> Result<()> {
        let set = self.llm.set_api_key(provider, key).await;
        set.map_err(|error| match error.kind {
            LlmErrorKind::Refused => AgentError::Refused(error.message),
            _ => internal(error),
        })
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

    async fn compact(&self, session: SessionId) -> Result<()> {
        let session = self.find(&session).await?;
        self.detached(self.0.clone().compact_now(session)).await
    }

    async fn fork_session(
        &self,
        session: SessionId,
        at: Seq,
        key: RequestKey,
    ) -> Result<SessionId> {
        let session = self.find(&session).await?;
        self.detached(self.0.clone().fork(session, at, key)).await
    }

    async fn answer(&self, session: SessionId, question: QuestionId, reply: Reply) -> Result<()> {
        let session = self.find(&session).await?;
        self.detached(self.0.clone().reply_to(session, question, reply))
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
        let mut agents: BTreeMap<AgentId, AgentInfo> = {
            let state = self.state();
            let info = |agent: &Agent| AgentInfo {
                id: agent.def.id.clone(),
                description: agent.def.description.clone(),
                model: agent.def.model.clone(),
            };
            state
                .agents
                .values()
                .filter(|agent| !agent.gone.is_cancelled())
                .map(|agent| (agent.def.id.clone(), info(agent)))
                .collect()
        };
        for role in roles::map_of(&self.config.join(roles::DIR)).into_values() {
            agents.entry(role.id.clone()).or_insert_with(|| AgentInfo {
                id: role.id.clone(),
                description: role.description.clone(),
                model: role.model.clone(),
            });
        }
        agents.into_values().collect()
    }

    fn resolve(&self, id: &AgentId, cwd: &Path) -> Option<AgentDef> {
        self.resolve_agent(id, cwd)
            .map(|agent| agent.def.as_ref().clone())
    }

    fn list_at(&self, cwd: &Path) -> Vec<AgentDef> {
        let registered: Vec<_> = {
            let state = self.state();
            state
                .agents
                .values()
                .filter(|agent| !agent.gone.is_cancelled())
                .map(|agent| (agent.def.id.clone(), agent.def.as_ref().clone()))
                .collect()
        };
        let mut agents: BTreeMap<AgentId, AgentDef> = registered.into_iter().collect();
        for role in roles::list_for(&self.config, cwd) {
            agents
                .entry(role.id.clone())
                .or_insert_with(|| roles::def(&role));
        }
        agents.into_values().collect()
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
impl Questions for Handle {
    async fn ask(&self, cx: &ToolCx, question: Question) -> Result<Reply> {
        let (session, turn) = (cx.session.clone(), cx.turn.clone());
        let asked = self.0.clone().ask_user(session, turn, question);
        let reply = self.detached(asked).await?;
        let ended = |_| internal("the turn ended before there was a reply");
        reply.await.map_err(ended)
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
