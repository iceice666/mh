//! The database file. Everything here blocks.

use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

use anyhow::{Context as _, bail};
use contract_session::{NewEvent, Seq, SessionHead, SessionId, StoredEvent, Timestamp};
use rusqlite::{Connection, OpenFlags, Row, TransactionBehavior, params};
use serde_json::Value;

/// The version of the tables and of the events in them. A change that an older mh
/// cannot read needs a new number and a migration.
const SCHEMA_VERSION: i64 = 1;

/// The deepest nesting of an event. `serde_json` writes any depth, but it reads only 127
/// levels, so a deeper event could never be read again.
const MAX_DEPTH: usize = 100;

fn is_deeper_than(value: &Value, levels: usize) -> bool {
    let is_deeper = |value: &Value| levels == 0 || is_deeper_than(value, levels - 1);
    match value {
        Value::Array(items) => items.iter().any(is_deeper),
        Value::Object(fields) => fields.values().any(is_deeper),
        _ => false,
    }
}

/// The connection that writes and the one that reads.
pub fn open(path: &Path) -> anyhow::Result<(Connection, Connection)> {
    // SQLite would make the file readable for others. Its other files get the mode of
    // this one.
    let mut options = std::fs::OpenOptions::new();
    options.append(true).create(true).mode(0o600).open(path)?;
    let mut writer = Connection::open(path)?;
    let mode: String =
        writer.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        bail!("SQLite cannot use a write-ahead log here (journal mode `{mode}`)");
    }
    writer.pragma_update(None, "synchronous", "FULL")?;
    // The `fsync` of macOS leaves data in the cache of the disk, where a power failure
    // can lose it.
    if cfg!(target_os = "macos") {
        writer.pragma_update(None, "fullfsync", true)?;
    }
    migrate(&mut writer)?;
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let reader = Connection::open_with_flags(path, flags)?;
    Ok((writer, reader))
}

fn migrate(db: &mut Connection) -> anyhow::Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    match version {
        SCHEMA_VERSION => return Ok(()),
        0 => {}
        newer if newer > SCHEMA_VERSION => bail!(
            "the database has the version {newer}, but this mh only knows {SCHEMA_VERSION}: \
             use a newer mh"
        ),
        other => bail!("the database has the unknown version {other}"),
    }
    tx.execute_batch(
        "CREATE TABLE events (
             session TEXT NOT NULL,
             seq     INTEGER NOT NULL,
             at      INTEGER NOT NULL,
             kind    TEXT NOT NULL,
             json    TEXT NOT NULL,
             PRIMARY KEY (session, seq)
         );
         CREATE INDEX events_by_kind ON events (kind, session, seq);",
    )?;
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    tx.commit().context("cannot make the tables")
}

/// Writes a batch in one transaction.
pub fn append(
    db: &mut Connection,
    session: &SessionId,
    events: Vec<NewEvent>,
) -> anyhow::Result<Vec<StoredEvent>> {
    if let Some(event) = events.iter().find(|e| is_deeper_than(&e.json, MAX_DEPTH)) {
        bail!("a `{}` event is nested too deeply", event.kind);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let last: i64 = tx.query_row(
        "SELECT COALESCE(MAX(seq), 0) FROM events WHERE session = ?1",
        [session.as_str()],
        |row| row.get(0),
    )?;
    let at = Timestamp::now();
    let mut stored = Vec::with_capacity(events.len());
    {
        let mut insert = tx.prepare_cached(
            "INSERT INTO events (session, seq, at, kind, json) VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        for (event, seq) in events.into_iter().zip(last + 1..) {
            insert.execute(params![
                session.as_str(),
                seq,
                at.0 as i64,
                event.kind,
                event.json.to_string()
            ])?;
            stored.push(StoredEvent {
                session: session.clone(),
                seq: seq as Seq,
                at,
                kind: event.kind,
                json: event.json,
            });
        }
    }
    tx.commit()?;
    Ok(stored)
}

/// Removes all events of a session.
pub fn delete(db: &Connection, session: &SessionId) -> anyhow::Result<()> {
    db.execute("DELETE FROM events WHERE session = ?1", [session.as_str()])?;
    Ok(())
}

const COLUMNS: &str = "session, seq, at, kind, json";

fn event(row: &Row<'_>) -> rusqlite::Result<StoredEvent> {
    let json: String = row.get(4)?;
    Ok(StoredEvent {
        session: SessionId(row.get(0)?),
        seq: row.get::<_, i64>(1)? as Seq,
        at: Timestamp(row.get::<_, i64>(2)? as u64),
        kind: row.get(3)?,
        json: serde_json::from_str(&json).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, Box::new(e))
        })?,
    })
}

pub fn read(
    db: &Connection,
    session: &SessionId,
    after: Seq,
    limit: u32,
) -> anyhow::Result<Vec<StoredEvent>> {
    let mut query = db.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM events WHERE session = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3"
    ))?;
    let after = i64::try_from(after).unwrap_or(i64::MAX);
    let rows = query.query_map(params![session.as_str(), after, limit], event)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub fn read_kinds(db: &Connection, kinds: &[String]) -> anyhow::Result<Vec<StoredEvent>> {
    let marks = vec!["?"; kinds.len()].join(", ");
    let mut query = db.prepare(&format!(
        "SELECT {COLUMNS} FROM events WHERE kind IN ({marks}) ORDER BY session, seq"
    ))?;
    let rows = query.query_map(rusqlite::params_from_iter(kinds), event)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub fn read_first(db: &Connection, kind: &str) -> anyhow::Result<Vec<StoredEvent>> {
    let mut query = db.prepare(&format!(
        "SELECT {COLUMNS} FROM events
         JOIN (SELECT session AS s, MIN(seq) AS first FROM events WHERE kind = ?1 GROUP BY session)
           ON session = s AND seq = first
         ORDER BY session"
    ))?;
    let rows = query.query_map([kind], event)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub fn heads(db: &Connection) -> anyhow::Result<Vec<SessionHead>> {
    // SQLite takes `at` from the row that has the maximum.
    let mut query = db.prepare("SELECT session, MAX(seq), at FROM events GROUP BY session")?;
    let rows = query.query_map([], |row| {
        Ok(SessionHead {
            session: SessionId(row.get(0)?),
            last_seq: row.get::<_, i64>(1)? as Seq,
            updated_at: Timestamp(row.get::<_, i64>(2)? as u64),
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}
