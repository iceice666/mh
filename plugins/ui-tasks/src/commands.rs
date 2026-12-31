//! The background commands of the session, as the panel shows them.

use contract_tools::{JobId, JobInfo, JobRead, JobState};

/// How much output of a command is kept for the last lines of its row.
const SHOW: usize = 8192;

/// One command in the panel.
#[derive(Clone, Debug)]
pub struct Command {
    pub info: JobInfo,
    /// The output read so far, the newest at the end.
    pub output: String,
    /// Where the next read starts.
    pub cursor: u64,
    /// How many bytes before `output` were dropped by the agent.
    pub dropped: u64,
}

impl Command {
    pub fn new(info: JobInfo) -> Self {
        Self {
            info,
            output: String::new(),
            cursor: 0,
            dropped: 0,
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(self.info.state, JobState::Starting | JobState::Running)
    }

    /// The last `lines` lines of the output, without the empty end.
    pub fn tail(&self, lines: usize) -> String {
        let text = self.output.trim_end_matches('\n');
        if text.is_empty() {
            return String::new();
        }
        let all: Vec<&str> = text.lines().collect();
        let start = all.len().saturating_sub(lines);
        all[start..].join("\n")
    }

    fn push(&mut self, text: &str) {
        self.output.push_str(text);
        if self.output.len() > SHOW {
            let mut cut = self.output.len() - SHOW;
            while !self.output.is_char_boundary(cut) {
                cut += 1;
            }
            self.output.drain(..cut);
        }
    }
}

/// Takes a new list of jobs from the agent. The rows that are still there keep their
/// cursor and output, so a subscription that starts again reads on from where it was.
pub fn snapshot(old: &[Command], list: Vec<JobInfo>) -> Vec<Command> {
    list.into_iter()
        .map(|info| match old.iter().find(|row| row.info.id == info.id) {
            Some(row) => Command {
                info,
                output: row.output.clone(),
                cursor: row.cursor,
                dropped: row.dropped,
            },
            None => Command::new(info),
        })
        .collect()
}

pub fn changed(rows: &mut Vec<Command>, info: JobInfo) -> bool {
    match rows.iter_mut().find(|row| row.info.id == info.id) {
        Some(row) => {
            if row.info == info {
                return false;
            }
            row.info = info;
            true
        }
        None => {
            rows.push(Command::new(info));
            true
        }
    }
}

pub fn removed(rows: &mut Vec<Command>, id: &JobId) -> bool {
    let before = rows.len();
    rows.retain(|row| row.info.id != *id);
    rows.len() != before
}

/// Takes one read of a command. Returns whether the row was there.
pub fn apply_read(rows: &mut [Command], id: &JobId, read: &JobRead) -> bool {
    let Some(row) = rows.iter_mut().find(|row| row.info.id == *id) else {
        return false;
    };
    row.cursor = read.next;
    row.dropped = read.dropped;
    row.push(&read.text);
    row.info.state = read.state;
    row.info.end = read.end.clone();
    row.info.output = read.total;
    true
}

#[cfg(test)]
mod tests {
    use contract_agent::{SessionId, Timestamp};
    use contract_tools::{JobEnd, JobInfo};

    use super::*;

    fn info(id: &str, state: JobState) -> JobInfo {
        JobInfo {
            id: JobId::new(id),
            session: SessionId::new("s"),
            command: "sleep 1".into(),
            cwd: "/".into(),
            state,
            end: None,
            started_at: Timestamp(0),
            ended_at: None,
            timeout: 60,
            output: 0,
            dropped: 0,
        }
    }

    fn read(text: &str, next: u64, state: JobState) -> JobRead {
        JobRead {
            text: text.into(),
            next,
            dropped: 0,
            total: next,
            more: false,
            state,
            end: (state == JobState::Ended).then_some(JobEnd::Exited),
        }
    }

    #[test]
    fn a_snapshot_keeps_the_cursor_of_a_job_that_is_still_there() {
        let mut rows = vec![Command::new(info("a", JobState::Running))];
        apply_read(
            &mut rows,
            &JobId::new("a"),
            &read("one\n", 4, JobState::Running),
        );
        let next = snapshot(
            &rows,
            vec![info("a", JobState::Ended), info("b", JobState::Running)],
        );
        assert_eq!(next[0].cursor, 4);
        assert_eq!(next[0].output, "one\n");
        assert_eq!(next[0].info.state, JobState::Ended);
        assert_eq!(next[1].cursor, 0);
        // Reading on gives only what came after the cursor.
        let mut next = next;
        apply_read(
            &mut next,
            &JobId::new("a"),
            &read("two\n", 8, JobState::Ended),
        );
        assert_eq!(next[0].output, "one\ntwo\n");
        assert_eq!(next[0].tail(1), "two");
        assert!(removed(&mut next, &JobId::new("a")));
        assert!(!removed(&mut next, &JobId::new("a")));
    }

    #[test]
    fn the_output_keeps_the_end() {
        let mut rows = vec![Command::new(info("a", JobState::Running))];
        let big = "x".repeat(SHOW + 500);
        apply_read(
            &mut rows,
            &JobId::new("a"),
            &read(&big, 10_000, JobState::Running),
        );
        assert!(rows[0].output.len() <= SHOW);
        assert!(rows[0].output.ends_with("xxxx"));
    }
}
