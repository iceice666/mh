use std::path::PathBuf;
use std::sync::Arc;

use contract_agent::{
    AgentInfo, AgentService, Answer, ApprovalId, EventStream, Listing, ModelId, ModelInfo,
    RequestKey, Result as AgentResult, Seq, SessionCursor, SessionId, SessionListStream,
    SessionOpts, SessionPage, TurnId, UserInput,
};
use contract_auth::{AccountInfo, AuthError, AuthService, CredentialRecord, HostId, ProviderId};
use contract_ui::{Action, ContributionId, UiError, UiFeed, UiFeedStream};
use mh_core::async_trait;
use rpc_protocol::{Method, RemoteError as _, agent, auth, ui};

use crate::follow::{Feed, Session, Sessions, follow};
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
        follow(self.0.clone(), Sessions).await
    }

    async fn set_model(&self, session: SessionId, model: Option<ModelId>) -> AgentResult<()> {
        self.call(agent::SetModel { session, model }).await
    }

    async fn prompt(
        &self,
        session: SessionId,
        input: UserInput,
        key: RequestKey,
    ) -> AgentResult<TurnId> {
        let params = agent::Prompt {
            session,
            input,
            key,
        };
        self.call(params).await
    }

    async fn cancel(&self, turn: TurnId) -> AgentResult<()> {
        self.call(agent::Cancel { turn }).await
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
