use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use contract_agent::{Seq, SessionId, SessionState, Timestamp};
use serde::{Deserialize, Serialize};
use ui_native_api::look::IconName;

use crate::model::{Request, Session, Snapshot};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    Needs,
    Missions,
    CatchUp,
    Later,
}

impl Page {
    pub const ALL: [Self; 4] = [Self::Needs, Self::Missions, Self::CatchUp, Self::Later];
    pub fn label(self) -> &'static str {
        match self {
            Self::Needs => "Needs You",
            Self::Missions => "Mission Control",
            Self::CatchUp => "While You Were Away",
            Self::Later => "Snoozed",
        }
    }
    pub fn icon(self) -> IconName {
        match self {
            Self::Needs => IconName::Inbox,
            Self::Missions => IconName::Monitor,
            Self::CatchUp => IconName::ListChecks,
            Self::Later => IconName::Clock,
        }
    }
}

/// Only session and request identifiers, high water marks and wake times are persisted.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Memory {
    pub pinned: HashSet<SessionId>,
    pub seen: HashMap<SessionId, Seq>,
    pub later: HashMap<String, u64>,
    pub done: HashMap<SessionId, Seq>,
    pub initialized: bool,
    pub include_older: bool,
}

#[derive(Clone)]
pub struct Item {
    pub session: Arc<Session>,
    pub request: Option<Request>,
    pub key: String,
}

impl Item {
    pub fn title(&self) -> String {
        let info = &self.session.info;
        if info.title.trim().is_empty() {
            "Untitled conversation".into()
        } else {
            info.title.clone()
        }
    }
    pub fn pending(&self) -> bool {
        matches!(
            self.session.info.state,
            SessionState::WaitingAnswer | SessionState::WaitingApproval
        )
    }
}

#[derive(Default)]
pub struct Queue {
    rows: [Vec<Item>; 4],
    pub running: usize,
    pub older: usize,
}

impl Queue {
    pub fn rows(&self, page: Page) -> &[Item] {
        &self.rows[page as usize]
    }

    pub fn build(snapshot: &Snapshot, memory: &Memory, now: u64) -> Self {
        let mut queue = Self::default();
        for session in &snapshot.sessions {
            let info = &session.info;
            let row = Item {
                session: session.clone(),
                request: None,
                key: info.id.0.clone(),
            };
            let idle = info.state == SessionState::Idle;
            if info.state == SessionState::Running {
                queue.running += 1;
            }
            let unseen = memory.seen.get(&info.id).copied().unwrap_or_default() < info.last_seq;
            // Keep the user's real archive untouched. This filter is local and reversible.
            let older = idle
                && !unseen
                && !memory.pinned.contains(&info.id)
                && info.outcome == Some(contract_agent::Outcome::Completed)
                && now.saturating_sub(info.active_at.0) >= 7 * 86_400_000;
            if !idle || memory.done.get(&info.id) != Some(&info.last_seq) {
                if older {
                    queue.older += 1;
                }
                if !older || memory.include_older {
                    queue.rows[Page::Missions as usize].push(row.clone());
                }
            }
            if idle && info.outcome.is_some() && unseen {
                queue.rows[Page::CatchUp as usize].push(row.clone());
            }
            if row.pending() && session.requests.is_empty() {
                // The stream is catching up or unavailable. Never offer an inferred decision.
                queue.rows[Page::Needs as usize].push(row);
            }
            for request in &session.requests {
                let key = format!("{}:{}:{}", info.id.0, request.seq(), request.key());
                let snoozed = memory.later.get(&key).is_some_and(|end| *end > now);
                let page = if snoozed { Page::Later } else { Page::Needs };
                queue.rows[page as usize].push(Item {
                    session: session.clone(),
                    request: Some(request.clone()),
                    key,
                });
            }
        }
        for rows in &mut queue.rows {
            rows.sort_by_key(|item| {
                (
                    !memory.pinned.contains(&item.session.info.id),
                    item.session.info.state == SessionState::Idle,
                )
            });
        }
        queue
    }
}

impl Memory {
    pub fn see(&mut self, session: &Session) {
        self.seen
            .insert(session.info.id.clone(), session.info.last_seq);
    }
    pub fn update(&mut self, snapshot: &Snapshot) {
        if !snapshot.ready || snapshot.error.is_some() {
            return;
        }
        if !self.initialized {
            // First launch is a baseline, not an inbox of every historic turn.
            for session in &snapshot.sessions {
                if session.info.state == SessionState::Idle {
                    self.see(session);
                }
            }
            self.initialized = true;
        }
        let now = Timestamp::now().0;
        self.later.retain(|_, wake| *wake > now);
    }
}
