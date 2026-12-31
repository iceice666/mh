use std::path::PathBuf;
use std::time::Duration;

use contract_agent::{
    AgentError, AgentId, AgentService, Answer, ApprovalId, Effort, Image, Mode, ModelId, Prompted,
    QuestionId, Reply, RequestKey, SessionId, SessionOpts, UserInput, WhenBusy,
};
use contract_workspace::{WorkspaceError, WorkspaceService};
use uuid::Uuid;

/// Before an answer is sent again.
const RETRY: Duration = Duration::from_secs(1);

/// A prompt on its way. When the user sends the same text again after an error, the keys
/// are the same too, so the server does the work only once.
#[derive(Clone, Debug)]
pub struct Prompt {
    /// `None` makes a new session.
    pub session: Option<SessionId>,
    /// What a new session starts with.
    pub start: Start,
    pub text: String,
    /// Pictures that go with the text.
    pub images: Vec<Image>,
    /// What happens when the session runs a turn.
    pub busy: WhenBusy,
    session_key: RequestKey,
    /// For the worktree of a new session.
    tree_key: RequestKey,
    pub key: RequestKey,
}

/// The agent that every server has.
pub const DEFAULT: &str = "default";

/// The settings of a new session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Start {
    /// `None` is the agent that every server has.
    pub agent: Option<AgentId>,
    pub model: Option<ModelId>,
    pub effort: Option<Effort>,
    pub mode: Mode,
    /// The working directory.
    pub cwd: Option<PathBuf>,
    /// The session works in a new worktree of this repository, with a new branch
    /// that starts from this one. The repository takes the place of `cwd`.
    pub worktree: Option<(PathBuf, String)>,
}

fn new_key() -> RequestKey {
    RequestKey(Uuid::new_v4().to_string())
}

impl Prompt {
    pub fn new(
        session: Option<SessionId>,
        start: Start,
        text: String,
        images: Vec<Image>,
        busy: WhenBusy,
    ) -> Self {
        Self {
            session,
            start,
            text,
            images,
            busy,
            session_key: new_key(),
            tree_key: new_key(),
            key: new_key(),
        }
    }

    pub fn is_same(&self, other: &Self) -> bool {
        let what = |p: &Self| (p.session.clone(), p.start.clone(), p.busy);
        what(self) == what(other) && self.text == other.text && self.images == other.images
    }

    /// Returns the session, and what became of the prompt. The session can be there also
    /// when the prompt was not accepted.
    pub async fn send(
        self,
        agent: &dyn AgentService,
        files: &dyn WorkspaceService,
    ) -> (Option<SessionId>, Result<Prompted, AgentError>) {
        let session = match self.session {
            Some(session) => session,
            None => {
                // The session is listed under the repository, and shares its rules.
                let (cwd, project) = match self.start.worktree {
                    None => (self.start.cwd, None),
                    Some((repo, base)) => {
                        let made = files.create_worktree(repo.clone(), base, self.tree_key);
                        match made.await {
                            Ok(tree) => (Some(tree.path), Some(repo)),
                            Err(error) => return (None, Err(no_worktree(error))),
                        }
                    }
                };
                let agent_id = self.start.agent.unwrap_or_else(|| AgentId::new(DEFAULT));
                let opts = SessionOpts {
                    model: self.start.model,
                    effort: self.start.effort,
                    mode: self.start.mode,
                    cwd,
                    project,
                    ..SessionOpts::new(agent_id)
                };
                match agent.create_session(opts, self.session_key).await {
                    Ok(session) => session,
                    Err(error) => return (None, Err(error)),
                }
            }
        };
        let input = UserInput {
            text: self.text,
            images: self.images,
        };
        let sent = agent.prompt(session.clone(), input, self.key, self.busy);
        (Some(session), sent.await)
    }
}

/// Answers a question of the agent, with the same patience as [`respond`].
pub async fn answer(
    agent: &dyn AgentService,
    session: SessionId,
    question: QuestionId,
    reply: Reply,
) -> Result<(), AgentError> {
    loop {
        let sent = agent.answer(session.clone(), question.clone(), reply.clone());
        match sent.await {
            Err(AgentError::Transport(_)) => tokio::time::sleep(RETRY).await,
            result => return result,
        }
    }
}

/// A lost connection stays one, so that the same prompt can be sent again.
fn no_worktree(error: WorkspaceError) -> AgentError {
    match error {
        WorkspaceError::Transport(why) => AgentError::Transport(why),
        error => AgentError::Refused(format!("there is no worktree for the session: {error}")),
    }
}

/// Answers a request. A lost connection is no reason to ask the user again: the turn
/// waits for the answer, and the same answer twice is safe.
pub async fn respond(
    agent: &dyn AgentService,
    session: SessionId,
    approval: ApprovalId,
    answer: Answer,
) -> Result<(), AgentError> {
    loop {
        let sent = agent.respond(session.clone(), approval.clone(), answer.clone());
        match sent.await {
            Err(AgentError::Transport(_)) => tokio::time::sleep(RETRY).await,
            result => return result,
        }
    }
}
