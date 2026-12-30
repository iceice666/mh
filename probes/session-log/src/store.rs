//! A stand-in for `session-sqlite`: one append-only table, and three ways to
//! reach it from tokio.

use std::path::Path;
use std::sync::{Arc, Mutex};

use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use tokio::sync::{broadcast, mpsc, oneshot};

#[derive(Clone)]
pub struct Event {
    pub kind: String,
    pub json: String,
}

#[derive(Clone, Copy, Debug)]
pub struct Mode {
    pub wal: bool,
    pub sync_full: bool,
    pub exclusive: bool,
}

impl Mode {
    pub const WAL_FULL: Mode = Mode {
        wal: true,
        sync_full: true,
        exclusive: false,
    };
    pub const WAL_NORMAL: Mode = Mode {
        wal: true,
        sync_full: false,
        exclusive: false,
    };
    pub const DELETE_FULL: Mode = Mode {
        wal: false,
        sync_full: true,
        exclusive: false,
    };
    pub const WAL_FULL_EXCL: Mode = Mode {
        wal: true,
        sync_full: true,
        exclusive: true,
    };

    pub fn name(self) -> &'static str {
        match (self.wal, self.sync_full, self.exclusive) {
            (true, true, false) => "wal-full",
            (true, false, false) => "wal-normal",
            (false, true, false) => "delete-full",
            (true, true, true) => "wal-full-excl",
            _ => "other",
        }
    }

    pub fn parse(s: &str) -> Mode {
        [
            Mode::WAL_FULL,
            Mode::WAL_NORMAL,
            Mode::DELETE_FULL,
            Mode::WAL_FULL_EXCL,
        ]
        .into_iter()
        .find(|m| m.name() == s)
        .expect("mode name")
    }
}

pub fn open(path: &Path, mode: Mode) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.pragma_update(
        None,
        "locking_mode",
        if mode.exclusive {
            "EXCLUSIVE"
        } else {
            "NORMAL"
        },
    )?;
    let journal = if mode.wal { "WAL" } else { "DELETE" };
    let got: String = conn.pragma_update_and_check(None, "journal_mode", journal, |r| r.get(0))?;
    assert_eq!(got.to_uppercase(), journal, "journal mode was not accepted");
    conn.pragma_update(
        None,
        "synchronous",
        if mode.sync_full { "FULL" } else { "NORMAL" },
    )?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS events (
             session TEXT NOT NULL,
             seq     INTEGER NOT NULL,
             kind    TEXT NOT NULL,
             json    TEXT NOT NULL,
             PRIMARY KEY (session, seq)
         ) WITHOUT ROWID;",
    )?;
    Ok(conn)
}

pub fn open_reader(path: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
}

/// Writes one batch in one transaction and gives it the next `seq` values of
/// its session. Returns the first and the last `seq`.
pub fn append(
    conn: &mut Connection,
    session: &str,
    events: &[Event],
) -> rusqlite::Result<(i64, i64)> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let first: i64 = tx.query_row(
        "SELECT COALESCE(MAX(seq), 0) + 1 FROM events WHERE session = ?1",
        [session],
        |r| r.get(0),
    )?;
    {
        let mut insert = tx.prepare_cached(
            "INSERT INTO events (session, seq, kind, json) VALUES (?1, ?2, ?3, ?4)",
        )?;
        for (i, e) in events.iter().enumerate() {
            insert.execute(params![session, first + i as i64, e.kind, e.json])?;
        }
    }
    tx.commit()?;
    Ok((first, first + events.len() as i64 - 1))
}

pub fn read_after(conn: &Connection, session: &str, after: i64) -> rusqlite::Result<Vec<i64>> {
    let mut st =
        conn.prepare_cached("SELECT seq FROM events WHERE session = ?1 AND seq > ?2 ORDER BY seq")?;
    let rows = st.query_map(params![session, after], |r| r.get(0))?;
    rows.collect()
}

pub struct Request {
    session: String,
    events: Vec<Event>,
    reply: oneshot::Sender<Result<(i64, i64), String>>,
}

/// What the writer thread publishes after each commit.
#[derive(Clone, Debug)]
pub struct Committed {
    pub session: Arc<str>,
    pub seq: i64,
}

#[derive(Clone)]
pub enum Store {
    /// One thread owns the connection. Requests arrive on a channel.
    Thread {
        tx: mpsc::UnboundedSender<Request>,
        tail: broadcast::Sender<Committed>,
    },
    /// The connection is in a mutex. Each append runs in `spawn_blocking`.
    Blocking(Arc<Mutex<Connection>>),
    /// The connection is in a mutex. The append runs on the async thread.
    Inline(Arc<Mutex<Connection>>),
}

impl Store {
    pub fn thread(mut conn: Connection, tail_capacity: usize) -> Store {
        let (tx, mut rx) = mpsc::unbounded_channel::<Request>();
        let (tail, _) = broadcast::channel(tail_capacity);
        let publish = tail.clone();
        std::thread::Builder::new()
            .name("session-writer".into())
            .spawn(move || {
                while let Some(req) = rx.blocking_recv() {
                    let result =
                        append(&mut conn, &req.session, &req.events).map_err(|e| e.to_string());
                    if let Ok((first, last)) = result {
                        let session: Arc<str> = req.session.as_str().into();
                        for seq in first..=last {
                            // No receiver is not an error.
                            let _ = publish.send(Committed {
                                session: session.clone(),
                                seq,
                            });
                        }
                    }
                    // The caller may have gone away. The batch stays committed.
                    let _ = req.reply.send(result);
                }
            })
            .expect("spawn writer thread");
        Store::Thread { tx, tail }
    }

    pub fn blocking(conn: Connection) -> Store {
        Store::Blocking(Arc::new(Mutex::new(conn)))
    }

    pub fn inline(conn: Connection) -> Store {
        Store::Inline(Arc::new(Mutex::new(conn)))
    }

    pub fn name(&self) -> &'static str {
        match self {
            Store::Thread { .. } => "writer thread",
            Store::Blocking(_) => "spawn_blocking",
            Store::Inline(_) => "inline",
        }
    }

    pub fn tail(&self) -> broadcast::Receiver<Committed> {
        match self {
            Store::Thread { tail, .. } => tail.subscribe(),
            _ => panic!("only the writer thread publishes"),
        }
    }

    pub async fn append(&self, session: String, events: Vec<Event>) -> Result<(i64, i64), String> {
        match self {
            Store::Thread { tx, .. } => {
                let (reply, wait) = oneshot::channel();
                tx.send(Request {
                    session,
                    events,
                    reply,
                })
                .map_err(|_| "writer thread is gone".to_string())?;
                wait.await
                    .map_err(|_| "writer thread dropped the request".to_string())?
            }
            Store::Blocking(conn) => {
                let conn = conn.clone();
                tokio::task::spawn_blocking(move || {
                    let mut conn = conn.lock().unwrap();
                    append(&mut conn, &session, &events).map_err(|e| e.to_string())
                })
                .await
                .map_err(|e| e.to_string())?
            }
            Store::Inline(conn) => {
                let mut conn = conn.lock().unwrap();
                append(&mut conn, &session, &events).map_err(|e| e.to_string())
            }
        }
    }
}
