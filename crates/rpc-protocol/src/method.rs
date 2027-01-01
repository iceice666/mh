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
        AGENT_SERVICE, AgentError, AgentId, AgentInfo, Answer, ApprovalId, Effort, Listing, Mode,
        ModelId, ModelInfo, Prompted, ProviderId, ProviderInfo, QuestionId, QueuedId, Reply,
        RequestKey, RoleInfo, Roles, RuleId, SearchCursor, SearchPage, Secret, Seq, SessionCursor,
        SessionId, SessionOpts, SessionPage, StoredRule, TurnId, UserInput, WhenBusy,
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
        "agent.service.list_roles" ListRoles {} -> Roles;
        "agent.service.save_role" SaveRole { role: RoleInfo } -> ();
        "agent.service.delete_role" DeleteRole { id: AgentId } -> ();
        "agent.service.list_providers" ListProviders {} -> Vec<ProviderInfo>;
        "agent.service.set_api_key" SetApiKey { provider: ProviderId, key: Option<Secret> } -> ();
        "agent.service.respond" Respond { session: SessionId, approval: ApprovalId, answer: Answer } -> ();
        "agent.service.answer" AnswerQuestion { session: SessionId, question: QuestionId, reply: Reply } -> ();
        "agent.service.compact" Compact { session: SessionId } -> ();
        "agent.service.fork_session" ForkSession { session: SessionId, at: Seq, key: RequestKey } -> SessionId;
        "agent.service.search" Search { text: String, after: Option<SearchCursor>, limit: u32 } -> SearchPage;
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

pub mod jobs {
    //! `tools.jobs`: the background commands of a session.

    use contract_session::SessionId;
    use contract_tools::{JobError, JobId, JobInfo, JobRead, JobsItem, ShellJobs, TOOLS_JOBS};

    crate::remote_service! { TOOLS_JOBS, ShellJobs, JobError;
        call "tools.jobs.list" ListJobs => list(session: SessionId) -> Vec<JobInfo>;
        call "tools.jobs.read" ReadJob => read(session: SessionId, job: JobId, cursor: u64) -> JobRead;
        call "tools.jobs.stop" StopJob => stop(session: SessionId, job: JobId) -> JobInfo;
        stream "tools.jobs.watch" WatchJobs => watch(session: SessionId) -> JobsItem;
    }
}

pub mod workspace {
    //! `WorkspaceService`.

    use std::path::PathBuf;

    use contract_workspace::{
        Branch, Change, CommitId, FileDiff, FileImage, FileText, Listing, RepoStatus, RequestKey,
        RestorePoint, Revert, Scope, SessionId, SnapshotId, WORKSPACE_SERVICE, WorkspaceError,
        WorkspaceService, Worktree,
    };

    crate::remote_service! { WORKSPACE_SERVICE, WorkspaceService, WorkspaceError;
        call "workspace.service.list" List => list(session: SessionId, dir: PathBuf) -> Listing;
        call "workspace.service.read" Read => read(session: SessionId, path: PathBuf) -> FileText;
        call "workspace.service.read_image" ReadImage => read_image(session: SessionId, path: PathBuf) -> FileImage;
        call "workspace.service.find" Find => find(session: SessionId, query: String, limit: u32) -> Vec<PathBuf>;
        call "workspace.service.status" Status => status(session: SessionId) -> Option<RepoStatus>;
        call "workspace.service.changes" Changes => changes(session: SessionId, scope: Scope) -> Vec<Change>;
        call "workspace.service.diff" Diff => diff(session: SessionId, scope: Scope, path: PathBuf) -> FileDiff;
        call "workspace.service.revert" RevertChanges => revert(session: SessionId, what: Revert) -> ();
        call "workspace.service.commit" Commit => commit(session: SessionId, message: String, paths: Vec<PathBuf>) -> CommitId;
        call "workspace.service.restore" Restore => restore(session: SessionId, to: RestorePoint) -> SnapshotId;
        call "workspace.service.branches" Branches => branches(repo: PathBuf) -> Vec<Branch>;
        call "workspace.service.create_worktree" CreateWorktree => create_worktree(repo: PathBuf, base: String, key: RequestKey) -> Worktree;
        call "workspace.service.list_worktrees" ListWorktrees => list_worktrees() -> Vec<Worktree>;
        call "workspace.service.remove_worktree" RemoveWorktree => remove_worktree(path: PathBuf, force: bool) -> ();
        stream "workspace.service.watch" Watch => watch(session: SessionId) -> ();
    }
}

pub mod terminal {
    //! `TerminalService`.

    use std::path::PathBuf;

    use contract_terminal::{
        Bytes, RequestKey, TERMINAL_SERVICE, TermItem, TermSize, TerminalError, TerminalId,
        TerminalInfo, TerminalService,
    };

    crate::remote_service! { TERMINAL_SERVICE, TerminalService, TerminalError;
        call "terminal.service.open" Open => open(cwd: PathBuf, size: TermSize, key: RequestKey) -> TerminalId;
        call "terminal.service.list" List => list() -> Vec<TerminalInfo>;
        call "terminal.service.write" Write => write(terminal: TerminalId, data: Bytes) -> ();
        call "terminal.service.resize" Resize => resize(terminal: TerminalId, size: TermSize) -> ();
        call "terminal.service.close" Close => close(terminal: TerminalId) -> ();
        stream "terminal.service.subscribe" Subscribe => subscribe(terminal: TerminalId) -> TermItem;
    }
}
