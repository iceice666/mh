use std::path::PathBuf;
use std::sync::Arc;

use contract_agent::{
    AgentId, AgentInfo, AgentService, Answer, ApprovalId, Effort, EventStream, Listing, Mode,
    ModelId, ModelInfo, Prompted, ProviderInfo, QuestionId, QueuedId, Reply, RequestKey,
    Result as AgentResult, RoleInfo, Roles, RuleId, SearchCursor, SearchPage, Secret, Seq,
    SessionCursor, SessionId, SessionListStream, SessionOpts, SessionPage, StoredRule, TurnId,
    UserInput, WhenBusy,
};
use contract_auth::{AccountInfo, AuthError, AuthService, CredentialRecord, HostId, ProviderId};
use contract_ui::{Action, ContributionId, UiError, UiFeed, UiFeedStream};
use futures_util::stream::BoxStream;
use mh_core::async_trait;
use rpc_protocol::{Caller, Method, RemoteError as _, Subscribed, agent, auth, ui};
use serde::de::DeserializeOwned;

use crate::follow::{Feed, Plain, Session, Sessions, follow};
use crate::link::Link;

pub struct Remote(pub Arc<Link>);

/// The connection for the Services that `rpc_protocol::remote_service!` wrote.
pub struct Wire(pub Arc<Link>);

#[async_trait]
impl Caller for Wire {
    async fn call<M: Method + 'static>(&self, params: M) -> Result<M::Output, M::Error> {
        let connection = self.0.connection().map_err(M::Error::transport)?;
        connection.call(params).await
    }

    async fn follow<M, T>(&self, params: M) -> Result<BoxStream<'static, T>, M::Error>
    where
        M: Method<Output = Subscribed> + Clone + Sync + 'static,
        T: DeserializeOwned + Send + 'static,
    {
        follow(self.0.clone(), Plain(params, std::marker::PhantomData)).await
    }
}

impl Remote {
    async fn call<M: Method>(&self, params: M) -> Result<M::Output, M::Error> {
        let connection = self.0.connection().map_err(M::Error::transport)?;
        connection.call(params).await
    }
}

#[async_trait]
impl AgentService for Remote {
    async fn list_agents(&self) -> AgentResult<Vec<AgentInfo>> {
        self.call(agent::ListAgents {}).await
    }

    async fn list_models(&self) -> AgentResult<Vec<ModelInfo>> {
        self.call(agent::ListModels {}).await
    }

    async fn create_session(&self, opts: SessionOpts, key: RequestKey) -> AgentResult<SessionId> {
        self.call(agent::CreateSession { opts, key }).await
    }

    async fn list_directories(&self, path: Option<PathBuf>) -> AgentResult<Listing> {
        self.call(agent::ListDirectories { path }).await
    }

    async fn list_sessions(
        &self,
        after: Option<SessionCursor>,
        limit: u32,
    ) -> AgentResult<SessionPage> {
        self.call(agent::ListSessions { after, limit }).await
    }

    async fn watch_sessions(&self) -> AgentResult<SessionListStream> {
        follow(self.0.clone(), Sessions::default()).await
    }

    async fn set_model(
        &self,
        session: SessionId,
        model: Option<ModelId>,
        effort: Option<Effort>,
    ) -> AgentResult<()> {
        let params = agent::SetModel {
            session,
            model,
            effort,
        };
        self.call(params).await
    }

    async fn set_mode(&self, session: SessionId, mode: Mode) -> AgentResult<()> {
        self.call(agent::SetMode { session, mode }).await
    }

    async fn prompt(
        &self,
        session: SessionId,
        input: UserInput,
        key: RequestKey,
        busy: WhenBusy,
    ) -> AgentResult<Prompted> {
        let params = agent::Prompt {
            session,
            input,
            key,
            busy,
        };
        self.call(params).await
    }

    async fn unqueue(&self, session: SessionId, queued: QueuedId) -> AgentResult<()> {
        self.call(agent::Unqueue { session, queued }).await
    }

    async fn rename_session(&self, session: SessionId, title: Option<String>) -> AgentResult<()> {
        self.call(agent::RenameSession { session, title }).await
    }

    async fn set_archived(&self, session: SessionId, archived: bool) -> AgentResult<()> {
        self.call(agent::SetArchived { session, archived }).await
    }

    async fn delete_session(&self, session: SessionId) -> AgentResult<()> {
        self.call(agent::DeleteSession { session }).await
    }

    async fn list_rules(&self, dir: Option<PathBuf>) -> AgentResult<Vec<StoredRule>> {
        self.call(agent::ListRules { dir }).await
    }

    async fn remove_rule(&self, rule: RuleId) -> AgentResult<()> {
        self.call(agent::RemoveRule { rule }).await
    }

    async fn list_roles(&self) -> AgentResult<Roles> {
        self.call(agent::ListRoles {}).await
    }

    async fn save_role(&self, role: RoleInfo) -> AgentResult<()> {
        self.call(agent::SaveRole { role }).await
    }

    async fn delete_role(&self, id: AgentId) -> AgentResult<()> {
        self.call(agent::DeleteRole { id }).await
    }

    async fn list_providers(&self) -> AgentResult<Vec<ProviderInfo>> {
        self.call(agent::ListProviders {}).await
    }

    async fn set_api_key(&self, provider: ProviderId, key: Option<Secret>) -> AgentResult<()> {
        self.call(agent::SetApiKey { provider, key }).await
    }

    async fn cancel(&self, turn: TurnId) -> AgentResult<()> {
        self.call(agent::Cancel { turn }).await
    }

    async fn fork_session(
        &self,
        session: SessionId,
        at: Seq,
        key: RequestKey,
    ) -> AgentResult<SessionId> {
        self.call(agent::ForkSession { session, at, key }).await
    }

    async fn search(
        &self,
        text: String,
        after: Option<SearchCursor>,
        limit: u32,
    ) -> AgentResult<SearchPage> {
        self.call(agent::Search { text, after, limit }).await
    }

    async fn compact(&self, session: SessionId) -> AgentResult<()> {
        self.call(agent::Compact { session }).await
    }

    async fn answer(
        &self,
        session: SessionId,
        question: QuestionId,
        reply: Reply,
    ) -> AgentResult<()> {
        let params = agent::AnswerQuestion {
            session,
            question,
            reply,
        };
        self.call(params).await
    }

    async fn respond(
        &self,
        session: SessionId,
        approval: ApprovalId,
        answer: Answer,
    ) -> AgentResult<()> {
        let params = agent::Respond {
            session,
            approval,
            answer,
        };
        self.call(params).await
    }

    async fn subscribe(&self, session: SessionId, after: Option<Seq>) -> AgentResult<EventStream> {
        follow(self.0.clone(), Session { session, after }).await
    }
}

#[async_trait]
impl AuthService for Remote {
    async fn host_id(&self) -> Result<HostId, AuthError> {
        self.call(auth::GetHostId {}).await
    }

    async fn import(&self, record: CredentialRecord) -> Result<AccountInfo, AuthError> {
        self.call(auth::Import { record }).await
    }

    async fn status(&self, provider: ProviderId) -> Result<Option<AccountInfo>, AuthError> {
        self.call(auth::Status { provider }).await
    }

    async fn logout(&self, provider: ProviderId) -> Result<(), AuthError> {
        self.call(auth::Logout { provider }).await
    }
}

#[async_trait]
impl UiFeed for Remote {
    async fn subscribe(&self) -> Result<UiFeedStream, UiError> {
        follow(self.0.clone(), Feed).await
    }

    async fn invoke(&self, id: ContributionId, action: Action) -> Result<Option<String>, UiError> {
        self.call(ui::Invoke { id, action }).await
    }
}
