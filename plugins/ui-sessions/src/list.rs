//! The sessions from `watch_sessions`, and what the list shows of them.

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use contract_agent::{Outcome, Seq, SessionId, SessionInfo, SessionState, Timestamp};
use contract_ui::AlertKind;
use serde::{Deserialize, Serialize};

/// For each top-level session, the positions and depths of all its descendants.
/// The rows and the filter counts share this index across frames and selections.
#[derive(Default)]
struct Families(HashMap<SessionId, Vec<(usize, usize)>>);

impl Families {
    fn build(sessions: &[SessionInfo]) -> Self {
        let mut children: HashMap<_, Vec<_>> = HashMap::new();
        for (at, session) in sessions.iter().enumerate() {
            if let Some(parent) = &session.parent {
                children.entry(&parent.session).or_default().push(at);
            }
        }
        // Only walk down from roots. Orphans and cycles cannot reach the list.
        let mut families = Self::default();
        for top in sessions.iter().filter(|s| s.parent.is_none()) {
            let Some(direct) = children.remove(&top.id) else {
                continue;
            };
            let mut below: Vec<_> = direct.into_iter().map(|at| (at, 1)).collect();
            let mut next = 0;
            while next < below.len() {
                let (at, depth) = below[next];
                if let Some(more) = children.remove(&sessions[at].id) {
                    below.extend(more.into_iter().map(|at| (at, depth + 1)));
                }
                next += 1;
            }
            families.0.insert(top.id.clone(), below);
        }
        families
    }
}

#[derive(Default)]
pub struct List {
    sessions: Vec<SessionInfo>,
    families: OnceCell<Families>,
    /// The sessions in the snapshot that is arriving.
    arriving: HashSet<SessionId>,
    /// The first snapshot is complete.
    is_live: bool,
    /// How far the user has looked at each session.
    pub seen: HashMap<SessionId, Seen>,
}

/// The newest of a session that was on the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub seq: Seq,
    /// The time of its last turn event then. A new name is nothing to read.
    pub at: Timestamp,
}

/// The one thing about a session that matters most.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    NeedsYou,
    Running,
    Failed,
    Unread,
    None,
}

impl Mark {
    /// What a screen reader says after the title.
    pub fn text(self) -> Option<&'static str> {
        match self {
            Self::NeedsYou => Some("waits for you"),
            Self::Running => Some("running"),
            Self::Failed => Some("failed"),
            Self::Unread => Some("unread"),
            Self::None => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    NeedsYou,
    Running,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    /// The sessions of one directory follow.
    Group {
        dir: PathBuf,
        title: String,
        count: usize,
        is_open: bool,
    },
    Session {
        info: Box<SessionInfo>,
        /// How many sessions are above it.
        depth: usize,
        mark: Mark,
    },
}

impl Filter {
    fn takes(self, mark: Mark) -> bool {
        match self {
            Self::All => true,
            Self::NeedsYou => mark == Mark::NeedsYou,
            Self::Running => matches!(mark, Mark::NeedsYou | Mark::Running),
        }
    }
}

/// The session can only go on after the user said something: an answer to a request,
/// or to a question of the agent.
fn waits_for_user(state: SessionState) -> bool {
    matches!(
        state,
        SessionState::WaitingApproval | SessionState::WaitingAnswer
    )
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

/// The name of a directory for the heading of its group.
pub fn dir_title(dir: &Path) -> String {
    match dir.file_name() {
        Some(name) => name.to_string_lossy().into_owned(),
        None => dir.to_string_lossy().into_owned(),
    }
}

/// How long ago something was, in a few characters.
pub fn ago(at: Timestamp, now: Timestamp) -> String {
    let seconds = now.0.saturating_sub(at.0) / 1000;
    match seconds {
        0..60 => "now".to_string(),
        60..3600 => format!("{}m", seconds / 60),
        3600..86_400 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86_400),
    }
}

impl List {
    pub fn sessions(&self) -> &[SessionInfo] {
        &self.sessions
    }

    pub fn get(&self, id: &SessionId) -> Option<&SessionInfo> {
        self.sessions.iter().find(|session| session.id == *id)
    }

    /// Whether the list knows all sessions. Before that, a session that is not in it
    /// can still exist.
    pub fn is_live(&self) -> bool {
        self.is_live
    }

    /// A snapshot begins. The old sessions stay until its end, so that the list does not
    /// become empty for a moment.
    pub fn start(&mut self) {
        self.arriving.clear();
    }

    /// Takes over a session. Returns what the user should hear about it, if the change
    /// is one of those.
    pub fn set(&mut self, session: SessionInfo) -> Option<AlertKind> {
        self.arriving.insert(session.id.clone());
        let old = self.sessions.iter_mut().find(|s| s.id == session.id);
        let Some(old) = old else {
            self.families.take();
            self.sessions.push(session);
            return None;
        };
        if old.parent != session.parent {
            self.families.take();
        }
        let before = std::mem::replace(old, session.clone());
        // What a child session does is a part of the turn above it.
        if session.parent.is_some() {
            return None;
        }
        let waits = |info: &SessionInfo| waits_for_user(info.state);
        let is_idle = |info: &SessionInfo| info.state == SessionState::Idle;
        if waits(&session) && !waits(&before) {
            Some(AlertKind::NeedsYou)
        } else if is_idle(&session) && !is_idle(&before) {
            match session.outcome {
                Some(Outcome::Completed) => Some(AlertKind::Done),
                Some(Outcome::Failed) => Some(AlertKind::Failed),
                // The user stopped it.
                Some(Outcome::Cancelled) | None => None,
            }
        } else {
            None
        }
    }

    pub fn end(&mut self) {
        self.families.take();
        let arrived = std::mem::take(&mut self.arriving);
        self.sessions
            .retain(|session| arrived.contains(&session.id));
        if !self.is_live {
            // What was there before this window knew about it is not new.
            for session in &self.sessions {
                let seen = Seen {
                    seq: session.last_seq,
                    at: session.active_at,
                };
                self.seen.entry(session.id.clone()).or_insert(seen);
            }
        }
        self.is_live = true;
        self.seen.retain(|id, _| arrived.contains(id));
    }

    /// The session was deleted.
    pub fn remove(&mut self, id: &SessionId) {
        self.families.take();
        self.sessions.retain(|session| session.id != *id);
        self.seen.remove(id);
    }

    /// The session is on the screen. Returns whether that was news.
    pub fn look(&mut self, id: &SessionId) -> bool {
        let Some(session) = self.get(id) else {
            return false;
        };
        let seen = Seen {
            seq: session.last_seq,
            at: session.active_at,
        };
        self.seen.insert(id.clone(), seen) != Some(seen)
    }

    fn is_unread(&self, session: &SessionInfo) -> bool {
        let has_news = match self.seen.get(&session.id) {
            Some(seen) => session.active_at > seen.at,
            None => true,
        };
        has_news && session.outcome.is_some() && session.state == SessionState::Idle
    }

    /// The sessions below this one, at any depth.
    fn below(&self, top: &SessionInfo) -> impl Iterator<Item = (&SessionInfo, usize)> {
        let families = self
            .families
            .get_or_init(|| Families::build(&self.sessions));
        families
            .0
            .get(&top.id)
            .into_iter()
            .flatten()
            .map(|&(at, depth)| (&self.sessions[at], depth))
    }

    /// The mark of a session that the user made. A call in a session below it that
    /// waits for an answer counts for it.
    pub fn mark(&self, session: &SessionInfo) -> Mark {
        let waits = |s: &SessionInfo| waits_for_user(s.state);
        if waits(session) || self.below(session).any(|(s, _)| waits(s)) {
            Mark::NeedsYou
        } else if session.state == SessionState::Running {
            Mark::Running
        } else if session.outcome == Some(Outcome::Failed) {
            Mark::Failed
        } else if self.is_unread(session) {
            Mark::Unread
        } else {
            Mark::None
        }
    }

    /// What the user has to do in a session with [`Mark::NeedsYou`]: allow a call, or
    /// answer a question. It can be in a session below it.
    pub fn wants(&self, session: &SessionInfo) -> &'static str {
        let is_asked = |s: &SessionInfo| s.state == SessionState::WaitingApproval;
        match is_asked(session) || self.below(session).any(|(s, _)| is_asked(s)) {
            true => "Approve",
            false => "Answer",
        }
    }

    /// How many sessions a filter shows, without the ones below another one.
    pub fn count(&self, filter: Filter) -> usize {
        let tops = self.sessions.iter().filter(|s| s.parent.is_none());
        let shown = tops.filter(|s| !s.archived && filter.takes(self.mark(s)));
        shown.count()
    }

    /// The archived sessions that the user made, the newest first.
    pub fn archived(&self) -> Vec<&SessionInfo> {
        let is_archived = |s: &&SessionInfo| s.archived && s.parent.is_none();
        let mut archived: Vec<_> = self.sessions.iter().filter(is_archived).collect();
        archived.sort_by_key(|s| std::cmp::Reverse((s.active_at, s.id.clone())));
        archived
    }

    /// The rows of the list: the projects with their sessions, the newest first. A
    /// session in a worktree is under the repository that the worktree is of.
    pub fn rows(&self, filter: Filter, query: &str, closed: &HashSet<PathBuf>) -> Vec<Row> {
        let query = query.trim().to_lowercase();
        let fits = |session: &SessionInfo| {
            if query.is_empty() {
                return true;
            }
            let dir = session.cwd.to_string_lossy().to_lowercase();
            let project = session.project.to_string_lossy().to_lowercase();
            title(session).to_lowercase().contains(&query)
                || dir.contains(&query)
                || project.contains(&query)
        };
        let mut tops: Vec<(&SessionInfo, Mark)> = Vec::new();
        for session in &self.sessions {
            if session.parent.is_some() || session.archived || !fits(session) {
                continue;
            }
            let mark = self.mark(session);
            if filter.takes(mark) {
                tops.push((session, mark));
            }
        }
        tops.sort_by_key(|(s, _)| std::cmp::Reverse((s.active_at, &s.id)));

        // The directory of the newest session comes first.
        let mut dirs = Vec::new();
        let mut groups: HashMap<_, Vec<_>> = HashMap::new();
        for (session, mark) in tops {
            let dir = &session.project;
            let group = groups.entry(dir).or_insert_with(|| {
                dirs.push(dir);
                Vec::new()
            });
            group.push((session, mark));
        }
        let mut rows = Vec::new();
        for dir in dirs {
            let of_dir = &groups[dir];
            let is_open = !closed.contains(dir);
            rows.push(Row::Group {
                dir: dir.clone(),
                title: dir_title(dir),
                count: of_dir.len(),
                is_open,
            });
            if !is_open {
                continue;
            }
            for (session, mark) in of_dir {
                rows.push(Row::Session {
                    info: Box::new((*session).clone()),
                    depth: 0,
                    mark: *mark,
                });
                // The sessions below are of interest only while the turn runs.
                if session.state == SessionState::Idle {
                    continue;
                }
                let mut below: Vec<_> = self.below(session).collect();
                below.sort_by_key(|(s, _)| (s.active_at, &s.id));
                for (child, depth) in below {
                    let mark = match child.state {
                        SessionState::WaitingApproval | SessionState::WaitingAnswer => {
                            Mark::NeedsYou
                        }
                        SessionState::Running => Mark::Running,
                        SessionState::Idle => Mark::None,
                    };
                    rows.push(Row::Session {
                        info: Box::new(child.clone()),
                        depth,
                        mark,
                    });
                }
            }
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use contract_agent::{AgentId, Mode, ParentTurn, TurnId};

    use super::*;

    fn session(id: &str, active_at: u64) -> SessionInfo {
        SessionInfo {
            id: SessionId::new(id),
            agent: AgentId::new("default"),
            model: None,
            parent: None,
            cwd: "/work/app".into(),
            project: "/work/app".into(),
            title: format!("{id}\n"),
            state: SessionState::Idle,
            last_seq: 1,
            updated_at: Timestamp(active_at),
            archived: false,
            effort: None,
            mode: Mode::Ask,
            outcome: None,
            active_at: Timestamp(active_at),
        }
    }

    fn below(id: &str, parent: &str, active_at: u64) -> SessionInfo {
        SessionInfo {
            parent: Some(ParentTurn {
                session: SessionId::new(parent),
                turn: TurnId::new("t"),
            }),
            ..session(id, active_at)
        }
    }

    /// The rows as lines: a directory, or a session with its depth and its mark.
    fn lines(list: &List, filter: Filter, query: &str) -> Vec<String> {
        let rows = list.rows(filter, query, &HashSet::new());
        let line = |row: Row| match row {
            Row::Group { title, count, .. } => format!("{title} ({count})"),
            Row::Session { info, depth, mark } => {
                let mark = mark.text().map(|mark| format!(", {mark}"));
                format!(
                    "{}{}{}",
                    "  ".repeat(depth + 1),
                    title(&info),
                    mark.unwrap_or_default()
                )
            }
        };
        rows.into_iter().map(line).collect()
    }

    #[test]
    fn switching_with_many_child_sessions() {
        let mut list = List::default();
        list.start();
        for n in 0..500 {
            let parent = format!("parent-{n}");
            list.set(session(&parent, n));
            list.set(below(&format!("child-{n}"), &parent, n));
        }
        list.end();
        list.look(&SessionId::new("parent-1"));
        assert_eq!(list.rows(Filter::All, "", &HashSet::new()).len(), 501);
        let counts = [Filter::All, Filter::NeedsYou, Filter::Running].map(|f| list.count(f));
        assert_eq!(counts, [500, 0, 0]);

        // A state change keeps the index but its ancestors see the new mark.
        let waiting = |parent| SessionInfo {
            state: SessionState::WaitingApproval,
            ..below("child-1", parent, 1)
        };
        list.set(waiting("parent-1"));
        let mark =
            |list: &List, n| list.mark(list.get(&SessionId::new(format!("parent-{n}"))).unwrap());
        assert_eq!(mark(&list, 1), Mark::NeedsYou);
        // Both reparenting and removal can invalidate the cached positions.
        list.set(waiting("parent-2"));
        assert_eq!(mark(&list, 1), Mark::None);
        assert_eq!(mark(&list, 2), Mark::NeedsYou);
        list.remove(&SessionId::new("child-0"));
        assert_eq!(mark(&list, 2), Mark::NeedsYou);
        list.remove(&SessionId::new("child-1"));
        assert_eq!(list.count(Filter::NeedsYou), 0);
    }

    #[test]
    fn a_snapshot_takes_the_place_of_the_list() {
        let mut list = List::default();
        let titles = |list: &List| -> Vec<String> {
            let sessions = lines(list, Filter::All, "").into_iter().skip(1);
            sessions.map(|line| line.trim().to_string()).collect()
        };
        list.start();
        list.set(session("a", 1));
        list.set(session("b", 2));
        assert!(!list.is_live());
        list.end();
        assert!(list.is_live());
        assert_eq!(titles(&list), ["b", "a"]);
        list.set(session("a", 3));
        assert_eq!(titles(&list), ["a", "b"]);
        list.start();
        list.set(session("c", 4));
        assert_eq!(titles(&list), ["c", "a", "b"]);
        list.end();
        assert_eq!(titles(&list), ["c"]);
        list.remove(&SessionId::new("c"));
        assert!(titles(&list).is_empty());
    }

    #[test]
    fn a_session_in_a_worktree_is_under_its_repository() {
        let mut list = List::default();
        list.start();
        let in_tree = SessionInfo {
            cwd: "/trees/app-fix".into(),
            ..session("in a worktree", 2)
        };
        for info in [session("in the repository", 1), in_tree] {
            list.set(info);
        }
        list.end();
        let expected = ["app (2)", "  in a worktree", "  in the repository"];
        assert_eq!(lines(&list, Filter::All, ""), expected);
        // The search finds it by the directory that it works in.
        assert_eq!(lines(&list, Filter::All, "app-fix").len(), 2);
    }

    #[test]
    fn the_sessions_are_grouped_by_their_directory() {
        let mut list = List::default();
        list.start();
        let other = SessionInfo {
            cwd: "/work/site".into(),
            project: "/work/site".into(),
            ..session("old in site", 1)
        };
        let archived = SessionInfo {
            archived: true,
            ..session("archived", 9)
        };
        let running = SessionInfo {
            state: SessionState::Running,
            ..session("running", 5)
        };
        let failed = SessionInfo {
            outcome: Some(Outcome::Failed),
            ..session("failed", 3)
        };
        let asking = SessionInfo {
            state: SessionState::WaitingApproval,
            ..below("child that asks", "running", 6)
        };
        let deeper = below("deeper", "child that asks", 7);
        let idle_child = below("child of an idle one", "failed", 4);
        for info in [other, archived, running, failed, asking, deeper, idle_child] {
            list.set(info);
        }
        list.end();
        let expected = [
            "app (2)",
            // A call below it waits, so the session that the user made says so.
            "  running, waits for you",
            "    child that asks, waits for you",
            "      deeper",
            "  failed, failed",
            "site (1)",
            "  old in site",
        ];
        assert_eq!(lines(&list, Filter::All, ""), expected);
        assert_eq!(lines(&list, Filter::NeedsYou, "").len(), 4);
        assert_eq!(lines(&list, Filter::Running, "").len(), 4);
        let counts = [Filter::All, Filter::NeedsYou, Filter::Running].map(|f| list.count(f));
        assert_eq!(counts, [3, 1, 1]);
        let running = list.get(&SessionId::new("running")).unwrap();
        assert_eq!(list.wants(running), "Approve");
        let question = SessionInfo {
            state: SessionState::WaitingAnswer,
            ..session("question", 8)
        };
        assert_eq!(list.wants(&question), "Answer");
        // The search looks at the title and at the directory.
        assert_eq!(
            lines(&list, Filter::All, "SITE"),
            ["site (1)", "  old in site"]
        );
        assert_eq!(
            lines(&list, Filter::All, " fail "),
            ["app (1)", "  failed, failed"]
        );
        assert!(lines(&list, Filter::All, "nothing").is_empty());
        let titles: Vec<String> = list.archived().into_iter().map(title).collect();
        assert_eq!(titles, ["archived"]);

        // A closed directory keeps its heading.
        let closed = HashSet::from([PathBuf::from("/work/app")]);
        let rows = list.rows(Filter::All, "", &closed);
        assert_eq!(rows.len(), 3);
        assert!(matches!(
            &rows[0],
            Row::Group {
                is_open: false,
                count: 2,
                ..
            }
        ));
    }

    #[test]
    fn what_the_user_has_not_seen_is_unread() {
        let mut list = List::default();
        let done = |id: &str, at: u64| SessionInfo {
            outcome: Some(Outcome::Completed),
            ..session(id, at)
        };
        list.start();
        list.set(done("old", 1));
        list.end();
        // What was there at the start is not news.
        assert_eq!(list.mark(&done("old", 1)), Mark::None);
        // A turn of another client ended.
        list.set(done("old", 5));
        list.set(done("new", 6));
        let marks =
            |list: &List| -> Vec<Mark> { list.sessions().iter().map(|s| list.mark(s)).collect() };
        assert_eq!(marks(&list), [Mark::Unread, Mark::Unread]);
        assert!(list.look(&SessionId::new("old")));
        assert!(!list.look(&SessionId::new("old")));
        assert!(!list.look(&SessionId::new("none")));
        assert_eq!(marks(&list), [Mark::None, Mark::Unread]);
        // A new name is nothing to read.
        let renamed = SessionInfo {
            last_seq: 9,
            updated_at: Timestamp(8),
            ..done("old", 5)
        };
        list.set(renamed);
        assert_eq!(marks(&list)[0], Mark::None);
        // A deleted session leaves nothing.
        list.remove(&SessionId::new("old"));
        assert!(!list.seen.contains_key(&SessionId::new("old")));
    }

    #[test]
    fn the_user_hears_what_a_session_did() {
        let mut list = List::default();
        let with = |state, outcome| SessionInfo {
            state,
            outcome,
            ..session("s", 1)
        };
        use SessionState::{Idle, Running, WaitingApproval};
        assert_eq!(list.set(with(Running, None)), None);
        assert_eq!(
            list.set(with(WaitingApproval, None)),
            Some(AlertKind::NeedsYou)
        );
        assert_eq!(list.set(with(WaitingApproval, None)), None);
        assert_eq!(list.set(with(Running, None)), None);
        let done = with(Idle, Some(Outcome::Completed));
        assert_eq!(list.set(done.clone()), Some(AlertKind::Done));
        assert_eq!(list.set(done), None);
        list.set(with(Running, Some(Outcome::Completed)));
        let failed = with(Idle, Some(Outcome::Failed));
        assert_eq!(list.set(failed), Some(AlertKind::Failed));
        list.set(with(Running, Some(Outcome::Failed)));
        // The user stopped it, and knows.
        assert_eq!(list.set(with(Idle, Some(Outcome::Cancelled))), None);

        // A session below another one says nothing.
        let child = |state| SessionInfo {
            state,
            ..below("c", "s", 2)
        };
        list.set(child(Running));
        assert_eq!(list.set(child(WaitingApproval)), None);
        assert_eq!(list.set(child(Idle)), None);
    }

    #[test]
    fn a_time_is_short() {
        let now = Timestamp(10 * 86_400_000);
        let before = |seconds: u64| Timestamp(now.0 - seconds * 1000);
        for (seconds, expected) in [
            (0, "now"),
            (59, "now"),
            (60, "1m"),
            (3599, "59m"),
            (3600, "1h"),
            (86_399, "23h"),
            (86_400, "1d"),
            (5 * 86_400, "5d"),
        ] {
            assert_eq!(ago(before(seconds), now), expected);
        }
        // The clock of the agent can be ahead.
        assert_eq!(ago(Timestamp(now.0 + 5000), now), "now");
    }
}
