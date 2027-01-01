//! The display protocol deliberately omits credentials, request keys, rules,
//! images, provider metadata and private reasoning blocks.
use std::collections::HashSet;
use std::convert::Infallible;
use std::time::Duration;

use axum::extract::{Extension, Path, Query, State};
use axum::response::{IntoResponse, Response, Sse, sse::Event};
use contract_agent::{
    AgentError, LiveEvent, Outcome, SessionEvent, SessionId, SessionInfo, SessionItem,
    SessionListItem,
};
use contract_llm::Block;
use futures_util::{Stream, StreamExt, stream};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    Web,
    api::{Result, summary},
    http::Login,
};

/// The HTTP body pulls one item at a time. No unbounded per-device buffers.
/// Check revocation before *every* frame, including during history replay;
/// also close quiet subscriptions within one second of revocation.
fn sse(
    web: Web,
    login: Login,
    scope: Option<SessionInfo>,
    events: impl Stream<Item = Value> + Send + 'static,
) -> Response {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let state = (events.boxed(), tick, 0, web, login, scope);
    let frames = stream::unfold(state, |mut state| async move {
        let (events, tick, count, web, login, scope) = &mut state;
        loop {
            let value = tokio::select! {
                item = events.next() => Some(item?),
                _ = tick.tick() => {
                    *count = (*count + 1) % 10;
                    (*count == 0).then(|| json!({"kind":"ping"}))
                }
            };
            // Recheck *after* waiting: a directory can be replaced by a
            // symlink while a stream is idle, just as a device can be revoked.
            if !web.devices.valid(&login.0, &web.origin)
                || scope.as_ref().is_some_and(|s| !web.visible(s))
            {
                return None;
            }
            if let Some(value) = value {
                let event = Event::default().data(value.to_string());
                return Some((Ok::<_, Infallible>(event), state));
            }
        }
    });
    Sse::new(frames).into_response()
}

pub async fn inbox(State(web): State<Web>, Extension(login): Extension<Login>) -> Result<Response> {
    let mut source = web.agent.watch_sessions().await?;
    let mut sessions = Vec::new();
    let mut visible = HashSet::new();
    loop {
        match source.next().await {
            Some(SessionListItem::Session(s)) if web.visible(&s) => {
                sessions.push(summary(&s));
                visible.insert(s.id);
            }
            Some(SessionListItem::SnapshotEnd) => break,
            Some(_) => {}
            None => return Err(AgentError::Internal("no snapshot".into()).into()),
        }
    }
    let initial = stream::once(async move { json!({"kind":"snapshot","sessions":sessions}) });
    let check = web.clone();
    // On lag, watch_sessions sends removals followed by the replacement
    // rows. Never expose even ids for sessions that were never in scope.
    let changes = source.filter_map(move |item| {
        std::future::ready(match item {
            SessionListItem::Session(s) if check.visible(&s) => {
                visible.insert(s.id.clone());
                Some(json!({"kind":"session","session":summary(&s)}))
            }
            SessionListItem::Session(SessionInfo { id, .. }) | SessionListItem::Removed(id)
                if visible.remove(&id) =>
            {
                Some(json!({"kind":"removed","id":id}))
            }
            _ => None,
        })
    });
    Ok(sse(web, login, None, initial.chain(changes)))
}

#[derive(Deserialize)]
pub struct Cursor {
    after: Option<u64>,
}
pub async fn conversation(
    State(web): State<Web>,
    Extension(login): Extension<Login>,
    Path(id): Path<SessionId>,
    Query(cursor): Query<Cursor>,
) -> Result<Response> {
    let info = web.find(&id).await?;
    let events = match web.agent.subscribe(id.clone(), cursor.after).await {
        Err(AgentError::CursorAhead) => stream::iter([SessionItem::Reset])
            .chain(web.agent.subscribe(id, None).await?)
            .boxed(),
        other => other?,
    };
    Ok(sse(
        web,
        login,
        Some(info),
        events.filter_map(|item| std::future::ready(display(item))),
    ))
}

fn display(item: SessionItem) -> Option<Value> {
    Some(match item {
        SessionItem::Reset => json!({"kind":"reset"}),
        SessionItem::Snapshot(reply) => {
            json!({"kind":"ready","text":reply.map(|r| r.text).unwrap_or_default()})
        }
        SessionItem::Live(live) => match live {
            LiveEvent::AssistantDelta { text, .. } => json!({"kind":"delta","text":text}),
            LiveEvent::ToolProgress { text, .. } => json!({"kind":"progress","text":text}),
            LiveEvent::Retrying { .. } => json!({"kind":"ready","text":""}),
            _ => return None,
        },
        SessionItem::Durable { seq, event, .. } => {
            let mut value = durable(event);
            value["seq"] = json!(seq);
            value
        }
    })
}
fn durable(event: SessionEvent) -> Value {
    use SessionEvent::*;
    match event {
        UserMessage { input, .. } => json!({"kind":"user","text":input.text}),
        TurnStarted { turn, .. } => json!({"kind":"started","turn":turn}),
        TurnEnded { turn, outcome, .. } => {
            json!({"kind":"ended","turn":turn,"outcome":Outcome::from(&outcome)})
        }
        AssistantMessage { content, .. } => {
            let mut text = String::new();
            let mut calls = Vec::new();
            for block in content {
                match block {
                    Block::Text { text: part, .. } => text.push_str(&part),
                    Block::ToolCall {
                        name, arguments, ..
                    } => calls.push(json!({"name":name,"arguments":arguments})),
                    Block::Reasoning { .. } => {}
                }
            }
            json!({"kind":"assistant","text":text,"calls":calls})
        }
        ToolResult { output, .. } => {
            json!({"kind":"tool","text":output.content,"is_error":output.is_error})
        }
        ApprovalRequested {
            turn,
            approval,
            call,
            ..
        } => {
            json!({"kind":"approval","turn":turn,"approval":approval,"name":call.name,"arguments":call.arguments})
        }
        ApprovalResolved { approval, answer } => {
            json!({"kind":"resolved","approval":approval,"allow":answer.is_approve()})
        }
        QuestionAsked {
            turn,
            question,
            ask,
        } => json!({"kind":"question","turn":turn,"question":question,"ask":ask}),
        QuestionAnswered { question, reply } => {
            json!({"kind":"answered","question":question,"reply":reply})
        }
        InputQueued {
            queued, input, how, ..
        } => json!({"kind":"queued","queued":queued,"how":how,"text":input.text}),
        InputUnqueued { queued, .. } => json!({"kind":"unqueued","queued":queued}),
        _ => json!({"kind":"skip"}),
    }
}
