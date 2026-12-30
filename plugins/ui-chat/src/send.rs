use std::path::PathBuf;
use std::time::Duration;

use contract_agent::{
    AgentError, AgentId, AgentService, Answer, ApprovalId, Effort, Mode, ModelId, Prompted,
    RequestKey, SessionId, SessionOpts, UserInput, WhenBusy,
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
    /// What a new session starts with.
    pub start: Start,
    pub text: String,
    /// What happens when the session runs a turn.
    pub busy: WhenBusy,
    session_key: RequestKey,
    pub key: RequestKey,
}

/// The settings of a new session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Start {
    pub model: Option<ModelId>,
    pub effort: Option<Effort>,
    pub mode: Mode,
    /// The working directory.
    pub cwd: Option<PathBuf>,
}

fn new_key() -> RequestKey {
    RequestKey(Uuid::new_v4().to_string())
}

impl Prompt {
    pub fn new(session: Option<SessionId>, start: Start, text: String, busy: WhenBusy) -> Self {
        Self {
            session,
            start,
            text,
            busy,
            session_key: new_key(),
            key: new_key(),
        }
    }

    pub fn is_same(&self, other: &Self) -> bool {
        let what = |p: &Self| (p.session.clone(), p.start.clone(), p.busy);
        what(self) == what(other) && self.text == other.text
    }

    /// Returns the session, and what became of the prompt. The session can be there also
    /// when the prompt was not accepted.
    pub async fn send(
        self,
        agent: &dyn AgentService,
    ) -> (Option<SessionId>, Result<Prompted, AgentError>) {
        let session = match self.session {
            Some(session) => session,
            None => {
                let opts = SessionOpts {
                    model: self.start.model,
                    effort: self.start.effort,
                    mode: self.start.mode,
                    cwd: self.start.cwd,
                    ..SessionOpts::new(AgentId::new("default"))
                };
                match agent.create_session(opts, self.session_key).await {
                    Ok(session) => session,
                    Err(error) => return (None, Err(error)),
                }
            }
        };
        let input = UserInput { text: self.text };
        let sent = agent.prompt(session.clone(), input, self.key, self.busy);
        (Some(session), sent.await)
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
