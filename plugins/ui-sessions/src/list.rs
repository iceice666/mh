use std::collections::HashSet;

use contract_agent::{SessionId, SessionInfo};

/// The sessions from `watch_sessions`, the newest first.
#[derive(Default)]
pub struct List {
    sessions: Vec<SessionInfo>,
    /// The sessions in the snapshot that is arriving.
    seen: HashSet<SessionId>,
}

/// What the row of a session says.
pub fn title(session: &SessionInfo) -> String {
    let line = session
        .title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    match line.is_empty() {
        true => "New session".to_string(),
        false => line,
    }
}

impl List {
    pub fn sessions(&self) -> &[SessionInfo] {
        &self.sessions
    }

    /// A snapshot begins. The old sessions stay until its end, so that the list does not
    /// become empty for a moment.
    pub fn start(&mut self) {
        self.seen.clear();
    }

    pub fn set(&mut self, session: SessionInfo) {
        self.seen.insert(session.id.clone());
        match self.sessions.iter_mut().find(|s| s.id == session.id) {
            Some(old) => *old = session,
            None => self.sessions.push(session),
        }
    }

    pub fn end(&mut self) {
        let seen = std::mem::take(&mut self.seen);
        self.sessions.retain(|session| seen.contains(&session.id));
    }

    pub fn sort(&mut self) {
        self.sessions
            .sort_by(|a, b| (b.updated_at, &b.id).cmp(&(a.updated_at, &a.id)));
    }
}

#[cfg(test)]
mod tests {
    use contract_agent::{AgentId, SessionState, Timestamp};

    use super::*;

    fn session(id: &str, updated_at: u64) -> SessionInfo {
        SessionInfo {
            id: SessionId::new(id),
            agent: AgentId::new("default"),
            model: None,
            parent: None,
            cwd: "/".into(),
            title: format!("{id}\n"),
            state: SessionState::Idle,
            last_seq: 1,
            updated_at: Timestamp(updated_at),
        }
    }

    #[test]
    fn a_snapshot_takes_the_place_of_the_list() {
        let mut list = List::default();
        let titles = |list: &mut List| -> Vec<String> {
            list.sort();
            list.sessions().iter().map(title).collect()
        };
        list.start();
        list.set(session("a", 1));
        list.set(session("b", 2));
        list.end();
        assert_eq!(titles(&mut list), ["b", "a"]);
        list.set(session("a", 3));
        assert_eq!(titles(&mut list), ["a", "b"]);
        list.start();
        list.set(session("c", 4));
        assert_eq!(titles(&mut list), ["c", "a", "b"]);
        list.set(session("b", 2));
        list.end();
        assert_eq!(titles(&mut list), ["c", "b"]);
    }
}
