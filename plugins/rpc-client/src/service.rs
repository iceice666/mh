use std::sync::Arc;

use contract_agent::{
    AgentInfo, AgentService, Answer, ApprovalId, EventStream, ModelId, ModelInfo, RequestKey,
    Result, Seq, SessionCursor, SessionId, SessionListStream, SessionOpts, SessionPage, TurnId,
    UserInput,
};
use contract_auth::{AccountInfo, AuthError, AuthService, CredentialRecord, HostId, ProviderId};
use mh_core::async_trait;
use rpc_protocol::{Method, RemoteError as _, agent, auth};

use crate::follow::{Session, Sessions, follow};
use crate::link::Link;

pub struct Remote(pub Arc<Link>);

impl Remote {
    async fn call<M: Method>(&self, params: M) -> Result<M::Output, M::Error> {
        let connection = self.0.connection().map_err(M::Error::transport)?;
        connection.call(params).await
    }
}

#[async_trait]
impl AgentService for Remote {
    async fn list_agents(&self) -> Result<Vec<AgentInfo>> {
        self.call(agent::ListAgents {}).await
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>> {
        self.call(agent::ListModels {}).await
    }

    async fn create_session(&self, opts: SessionOpts, key: RequestKey) -> Result<SessionId> {
        self.call(agent::CreateSession { opts, key }).await
    }

    async fn list_sessions(&self, after: Option<SessionCursor>, limit: u32) -> Result<SessionPage> {
        self.call(agent::ListSessions { after, limit }).await
    }

    async fn watch_sessions(&self) -> Result<SessionListStream> {
        follow(self.0.clone(), Sessions).await
    }

    async fn set_model(&self, session: SessionId, model: Option<ModelId>) -> Result<()> {
        self.call(agent::SetModel { session, model }).await
    }

    async fn prompt(
        &self,
        session: SessionId,
        input: UserInput,
        key: RequestKey,
    ) -> Result<TurnId> {
        let params = agent::Prompt {
            session,
            input,
            key,
        };
        self.call(params).await
    }

    async fn cancel(&self, turn: TurnId) -> Result<()> {
        self.call(agent::Cancel { turn }).await
    }

    async fn respond(
        &self,
        session: SessionId,
        approval: ApprovalId,
        answer: Answer,
    ) -> Result<()> {
        let params = agent::Respond {
            session,
            approval,
            answer,
        };
        self.call(params).await
    }

    async fn subscribe(&self, session: SessionId, after: Option<Seq>) -> Result<EventStream> {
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
