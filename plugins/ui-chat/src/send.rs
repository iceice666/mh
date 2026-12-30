use std::path::PathBuf;
use std::time::Duration;

use contract_agent::{
    AgentError, AgentId, AgentService, Answer, ApprovalId, ModelId, RequestKey, SessionId,
    SessionOpts, UserInput,
};
use uuid::Uuid;

/// Before an answer is sent again.
const RETRY: Duration = Duration::from_secs(1);

/// A prompt on its way. When the user sends the same text again after an error, the keys
/// are the same too, so the server does the work only once.
#[derive(Clone, Debug)]
pub struct Prompt {
    /// `None` makes a new session.
    pub session: Option<SessionId>,
    pub model: Option<ModelId>,
    /// The working directory of a new session.
    pub cwd: Option<PathBuf>,
    pub text: String,
    session_key: RequestKey,
    key: RequestKey,
}

fn new_key() -> RequestKey {
    RequestKey(Uuid::new_v4().to_string())
}

impl Prompt {
    pub fn new(
        session: Option<SessionId>,
        model: Option<ModelId>,
        cwd: Option<PathBuf>,
        text: String,
    ) -> Self {
        Self {
            session,
            model,
            cwd,
            text,
            session_key: new_key(),
            key: new_key(),
        }
    }

    pub fn is_same(&self, other: &Self) -> bool {
        let what = |p: &Self| (p.session.clone(), p.model.clone(), p.cwd.clone());
        what(self) == what(other) && self.text == other.text
    }

    /// Returns the session. It can be there also when the prompt was not accepted.
    pub async fn send(self, agent: &dyn AgentService) -> (Option<SessionId>, Option<AgentError>) {
        let session = match self.session {
            Some(session) => session,
            None => {
                let opts = SessionOpts {
                    agent: AgentId::new("default"),
                    model: self.model,
                    parent: None,
                    cwd: self.cwd,
                };
                match agent.create_session(opts, self.session_key).await {
                    Ok(session) => session,
                    Err(error) => return (None, Some(error)),
                }
            }
        };
        let input = UserInput { text: self.text };
        let sent = agent.prompt(session.clone(), input, self.key).await;
        (Some(session), sent.err())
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
