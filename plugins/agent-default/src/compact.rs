//! The history that the model gets, and the summary that takes the place of its start
//! when it becomes too long. The log keeps everything: only the requests get shorter.

use std::sync::Arc;

use contract_agent::{
    AgentError, MAX_TITLE, Message, ModelId, RenamedBy, Result, Seq, SessionEvent, TurnOutcome,
};
use contract_llm::{Block, LlmRequest, LlmSink};

use crate::service::Service;
use crate::session::Session;
use crate::turn::{message, read_log, text_in};

/// A model call that reports more input than this part of the context of its model
/// makes the next call start from a summary.
pub const FULL: f64 = 0.8;

const SYSTEM: &str = "You write summaries of conversations between a user and an agent \
    that works on the files of a project. Another model goes on with the work, and your \
    summary is all that it knows of what came before.";

const ASK: &str = "Write the summary of this conversation now. It takes the place of all \
    messages above. Keep what somebody needs to go on with the work without a question: \
    what the user wants, also in the newest messages, with the exact words where they \
    matter; what was decided and why; which files were read or changed, with their paths, \
    and what is in them that matters; what was tried and did not work; what is done, and \
    what is still to do. Leave out what has no use any more. Write only the summary.";

const HEAD: &str = "This is a summary of the conversation up to here. The messages that it \
    is about are not in this request any more.";

/// The messages for the model: the newest summary, and what came after it.
pub fn history(events: &[(Seq, SessionEvent)]) -> Vec<Message> {
    let newest = events.iter().rev().find_map(|(_, event)| match event {
        SessionEvent::Compacted { summary, covers } if !summary.is_empty() => {
            Some((summary, *covers))
        }
        _ => None,
    });
    let Some((summary, covers)) = newest else {
        return events
            .iter()
            .filter_map(|(_, event)| message(event))
            .collect();
    };
    let later = events.iter().filter(|(seq, _)| *seq > covers);
    let mut messages = vec![Message::user(format!("{HEAD}\n\n{summary}"))];
    messages.extend(later.filter_map(|(_, event)| message(event)));
    messages
}

/// The last place where the history can be cut: after the result of a call, or after
/// the end of a turn. Not between a reply and the results of its calls: a provider
/// refuses a request with one and without the other.
fn cut(events: &[(Seq, SessionEvent)]) -> Option<Seq> {
    let is_end = |event: &SessionEvent| {
        matches!(
            event,
            SessionEvent::ToolResult { .. } | SessionEvent::TurnEnded { .. }
        )
    };
    let last = events.iter().rev().find(|(_, event)| is_end(event));
    last.map(|(seq, _)| *seq)
}

/// What the model for titles is asked for.
const TITLE_SYSTEM: &str = "You give titles to conversations between a user and an agent     that works on the files of a project.";
const TITLE_ASK: &str = "Write a title for the conversation above: what the user wants, in     six words at most, in the language of the user. Write only the title, without quotes     and without a period.";
/// The most of the first message and of the first reply that the model for titles
/// reads, in characters.
const TITLE_READS: usize = 2000;

/// One line that fits a list, from what a model wrote.
fn clean_title(text: &str) -> Option<String> {
    let line = text.lines().find(|line| !line.trim().is_empty())?;
    let marks: &[char] = &['"', '\'', '`', '*', '#', '.', ' ', '\u{201c}', '\u{201d}'];
    let title: String = line.trim_matches(marks).chars().take(MAX_TITLE).collect();
    let title = title.trim().to_string();
    (!title.is_empty() && !title.contains(char::is_control)).then_some(title)
}

impl Service {
    /// Whether the first turn of this session should end with a title from a model.
    /// Only for a session of the user that has no name, and only when a model for
    /// such work is set: the model of the session is too much for it.
    pub fn wants_title(&self, session: &Session) -> bool {
        let data = session.data();
        self.small_model.borrow().is_some()
            && session.parent.is_none()
            && data.name.is_none()
            && data.last_outcome.is_none()
    }

    /// Asks the small model for a title and writes it, when the first turn is done
    /// and the user gave no name meanwhile. A failure is no problem: the start of the
    /// first message stays the title.
    pub async fn write_title(&self, session: &Arc<Session>) {
        let is_done = |session: &Session| {
            let data = session.data();
            data.name.is_none() && data.last_outcome == Some(TurnOutcome::Completed)
        };
        let Some(model) = self
            .small_model
            .borrow()
            .clone()
            .filter(|_| is_done(session))
        else {
            return;
        };
        let Ok(events) = read_log(&*self.store, &session.id, 0).await else {
            return;
        };
        let short = |text: &str| text.chars().take(TITLE_READS).collect::<String>();
        let said = events.iter().find_map(|(_, event)| match event {
            SessionEvent::UserMessage { input, .. } => Some(short(&input.text)),
            _ => None,
        });
        let replied = events.iter().find_map(|(_, event)| match event {
            SessionEvent::AssistantMessage { content, .. } => {
                let text: String = content.iter().filter_map(text_in).collect();
                Some(short(&text)).filter(|text| !text.trim().is_empty())
            }
            _ => None,
        });
        let Some(said) = said else {
            return;
        };
        let mut about = format!("The user wrote:\n{said}");
        if let Some(replied) = replied {
            about.push_str(&format!("\n\nThe agent answered:\n{replied}"));
        }
        let request = LlmRequest {
            session: session.id.clone(),
            model,
            system: TITLE_SYSTEM.to_string(),
            messages: vec![Message::user(format!("{about}\n\n{TITLE_ASK}"))],
            tools: Vec::new(),
            allow_web_search: false,
            effort: None,
        };
        let reply = tokio::select! {
            reply = self.llm.call(request, LlmSink::new(|_| {})) => reply,
            () = self.gone.cancelled() => return,
            () = session.deleted.cancelled() => return,
        };
        let text = match reply {
            Ok(reply) => reply.content.iter().filter_map(text_in).collect::<String>(),
            Err(error) => {
                tracing::info!(session = %session.id, %error, "no title from the model");
                return;
            }
        };
        let Some(title) = clean_title(&text) else {
            return;
        };
        let _log = session.log.lock().await;
        // The user can have given a name while the model wrote.
        if session.data().name.is_some() {
            return;
        }
        let renamed = SessionEvent::SessionRenamed {
            title: Some(title),
            by: RenamedBy::Model,
        };
        if let Err(error) = self.append(session, &[renamed]).await {
            tracing::warn!(session = %session.id, %error, "cannot write the title");
        }
    }

    /// Asks a model for a summary of the history. Returns the event that puts it in
    /// the place of what it covers, or `None` when there is nothing to cover, or when
    /// the model gave none. The caller writes the event.
    pub async fn summary(
        &self,
        session: &Arc<Session>,
        model: &ModelId,
    ) -> Result<Option<SessionEvent>> {
        let events = read_log(&*self.store, &session.id, 0).await?;
        let Some(covers) = cut(&events) else {
            return Ok(None);
        };
        let covered = events.iter().rev().find_map(|(_, event)| match event {
            SessionEvent::Compacted { covers, .. } => Some(*covers),
            _ => None,
        });
        if covered.is_some_and(|before| before >= covers) {
            return Ok(None);
        }
        let part: Vec<_> = events
            .into_iter()
            .filter(|(seq, _)| *seq <= covers)
            .collect();
        let mut messages = history(&part);
        let model = self
            .small_model
            .borrow()
            .clone()
            .unwrap_or_else(|| model.clone());
        self.keep_seen_pictures(&mut messages, &model).await;
        messages.push(Message::user(ASK));
        let request = LlmRequest {
            session: session.id.clone(),
            model,
            system: SYSTEM.to_string(),
            messages,
            tools: Vec::new(),
            allow_web_search: false,
            effort: None,
        };
        // Nobody reads the summary while it is written.
        let reply = self.llm.call(request, LlmSink::new(|_| {})).await;
        let reply = reply.map_err(|error| AgentError::Internal(error.to_string()))?;
        let texts = reply.content.iter().filter_map(|block| match block {
            Block::Text { text, .. } => Some(text.as_str()),
            _ => None,
        });
        let summary = texts.collect::<Vec<_>>().join("\n").trim().to_string();
        match summary.is_empty() {
            true => Ok(None),
            false => Ok(Some(SessionEvent::Compacted { summary, covers })),
        }
    }

    /// Whether the last model call of the session took most of the context of the
    /// model.
    pub async fn is_full(&self, session: &Session, model: &ModelId) -> bool {
        let used = session.data().context;
        if used == 0 {
            return false;
        }
        let models = self.llm.models().await;
        let listed = models.into_iter().find(|listed| listed.id == *model);
        let window = listed.and_then(|listed| listed.context_window);
        window.is_some_and(|window| used as f64 > window as f64 * FULL)
    }
}

#[cfg(test)]
mod tests {
    use contract_agent::{RequestKey, TurnId, TurnOutcome, Usage, UserInput};
    use contract_llm::Block;
    use contract_session::ToolCallId;
    use contract_tools::ToolOutput;

    use super::*;

    fn events() -> Vec<(Seq, SessionEvent)> {
        let turn = TurnId::new("t");
        let user = |text: &str| SessionEvent::UserMessage {
            input: UserInput::new(text),
            queued: None,
        };
        let reply = |content| SessionEvent::AssistantMessage {
            turn: turn.clone(),
            reply: 0,
            origin: None,
            content,
            usage: Usage::default(),
            incomplete: false,
        };
        let text = |text: &str| Block::Text {
            text: text.to_string(),
            phase: None,
        };
        let call = Block::ToolCall {
            id: ToolCallId::new("c"),
            name: "read_file".to_string(),
            arguments: "{}".to_string(),
        };
        let all = vec![
            user("one"),
            SessionEvent::TurnStarted {
                turn: turn.clone(),
                key: RequestKey("k".into()),
            },
            reply(vec![text("first")]),
            SessionEvent::TurnEnded {
                turn: turn.clone(),
                outcome: TurnOutcome::Completed,
                usage: Usage::default(),
            },
            user("two"),
            reply(vec![call]),
            SessionEvent::ToolResult {
                turn: turn.clone(),
                call: ToolCallId::new("c"),
                output: ToolOutput::ok("the file"),
            },
            reply(vec![text("second")]),
        ];
        all.into_iter()
            .enumerate()
            .map(|(at, event)| (at as Seq + 1, event))
            .collect()
    }

    #[test]
    fn the_history_starts_at_the_newest_summary() {
        let mut events = events();
        assert_eq!(history(&events).len(), 6);
        // The last place for a cut is after the result, not after the reply that
        // follows it.
        assert_eq!(cut(&events), Some(7));
        assert_eq!(cut(&events[..6]), Some(4));
        assert_eq!(cut(&events[..3]), None);

        let summary = |text: &str, covers| SessionEvent::Compacted {
            summary: text.to_string(),
            covers,
        };
        events.push((9, summary("so far", 4)));
        let messages = history(&events);
        let Message::User { text, .. } = &messages[0] else {
            panic!("{messages:?}");
        };
        assert!(text.ends_with("\n\nso far"));
        // The summary, and then the second turn as it was.
        assert_eq!(messages.len(), 5);
        assert_eq!(messages[1], Message::user("two"));
        // A newer summary takes the place of the older one, and an empty one of
        // an older version of mh is not one.
        events.push((10, summary("all of it", 7)));
        events.push((11, summary("", 0)));
        let messages = history(&events);
        assert_eq!(messages.len(), 2);
        assert!(matches!(&messages[0], Message::User { text, .. } if text.ends_with("all of it")));
    }
}
