use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::message::RemoteError;

/// The parameters of one method of a remote Service.
pub trait Method: Serialize + DeserializeOwned + Send {
    const SERVICE: &'static str;
    /// With the name of the Service in front.
    const NAME: &'static str;
    type Output: Serialize + DeserializeOwned + Send;
    type Error: RemoteError;
}

macro_rules! methods {
    ($service:path, $error:ty;
     $($name:literal $type:ident { $($field:ident: $of:ty),* } -> $output:ty;)*) => {
        $(
            #[derive(Debug, serde::Serialize, serde::Deserialize)]
            pub struct $type {
                $(pub $field: $of,)*
            }

            impl $crate::Method for $type {
                const SERVICE: &'static str = $service;
                const NAME: &'static str = $name;
                type Output = $output;
                type Error = $error;
            }
        )*

        #[cfg(test)]
        #[test]
        fn the_names_begin_with_the_service() {
            for name in [$($name),*] {
                assert_eq!(name.rsplit_once('.').unwrap().0, $service);
            }
        }
    };
}

/// The number that the events of a subscription carry.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Subscribed {
    pub sub: u64,
}

pub mod agent {
    //! `AgentService`.

    use std::path::PathBuf;

    use contract_agent::{
        AGENT_SERVICE, AgentError, AgentInfo, Answer, ApprovalId, Effort, Listing, Mode, ModelId,
        ModelInfo, Prompted, ProviderId, ProviderInfo, QueuedId, RequestKey, RuleId, Secret, Seq,
        SessionCursor, SessionId, SessionOpts, SessionPage, StoredRule, TurnId, UserInput,
        WhenBusy,
    };

    use super::Subscribed;

    methods! { AGENT_SERVICE, AgentError;
        "agent.service.list_agents" ListAgents {} -> Vec<AgentInfo>;
        "agent.service.list_models" ListModels {} -> Vec<ModelInfo>;
        "agent.service.create_session" CreateSession { opts: SessionOpts, key: RequestKey } -> SessionId;
        "agent.service.list_directories" ListDirectories { path: Option<PathBuf> } -> Listing;
        "agent.service.list_sessions" ListSessions { after: Option<SessionCursor>, limit: u32 } -> SessionPage;
        "agent.service.watch_sessions" WatchSessions {} -> Subscribed;
        "agent.service.set_model" SetModel { session: SessionId, model: Option<ModelId>, effort: Option<Effort> } -> ();
        "agent.service.set_mode" SetMode { session: SessionId, mode: Mode } -> ();
        "agent.service.prompt" Prompt { session: SessionId, input: UserInput, key: RequestKey, busy: WhenBusy } -> Prompted;
        "agent.service.unqueue" Unqueue { session: SessionId, queued: QueuedId } -> ();
        "agent.service.cancel" Cancel { turn: TurnId } -> ();
        "agent.service.rename_session" RenameSession { session: SessionId, title: Option<String> } -> ();
        "agent.service.set_archived" SetArchived { session: SessionId, archived: bool } -> ();
        "agent.service.delete_session" DeleteSession { session: SessionId } -> ();
        "agent.service.list_rules" ListRules { dir: Option<PathBuf> } -> Vec<StoredRule>;
        "agent.service.remove_rule" RemoveRule { rule: RuleId } -> ();
        "agent.service.list_providers" ListProviders {} -> Vec<ProviderInfo>;
        "agent.service.set_api_key" SetApiKey { provider: ProviderId, key: Option<Secret> } -> ();
        "agent.service.respond" Respond { session: SessionId, approval: ApprovalId, answer: Answer } -> ();
        "agent.service.subscribe" Subscribe { session: SessionId, after: Option<Seq> } -> Subscribed;
    }
}

pub mod auth {
    //! `AuthService`.

    use contract_auth::{
        AUTH_SERVICE, AccountInfo, AuthError, CredentialRecord, HostId, ProviderId,
    };

    methods! { AUTH_SERVICE, AuthError;
        "auth.service.host_id" GetHostId {} -> HostId;
        "auth.service.import" Import { record: CredentialRecord } -> AccountInfo;
        "auth.service.status" Status { provider: ProviderId } -> Option<AccountInfo>;
        "auth.service.logout" Logout { provider: ProviderId } -> ();
    }
}

pub mod ui {
    //! `UiFeed`.

    use contract_ui::{Action, ContributionId, UI_FEED, UiError};

    use super::Subscribed;

    methods! { UI_FEED, UiError;
        "ui.feed.subscribe" Subscribe {} -> Subscribed;
        "ui.feed.invoke" Invoke { id: ContributionId, action: Action } -> Option<String>;
    }
}
