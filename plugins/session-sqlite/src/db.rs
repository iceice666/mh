//! The database file. Everything here blocks.

use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

use anyhow::{Context as _, bail};
use contract_session::{Found, NewEvent, Seq, SessionHead, SessionId, StoredEvent, Timestamp};
use rusqlite::{Connection, OpenFlags, Row, TransactionBehavior, params};
use serde_json::Value;

/// The version of the tables and of the events in them. A change that an older mh
/// cannot read needs a new number and a migration.
const SCHEMA_VERSION: i64 = 2;

/// The shortest word that the index of the texts can look up: it knows every three
/// characters that follow one another. A shorter word is looked for in every text.
const INDEXED_CHARS: usize = 3;

/// The most words of one search. More of them only make it slower.
const MAX_WORDS: usize = 16;

/// How many characters of the text a snippet has before the word, and in all.
const SNIPPET_BEFORE: usize = 30;
const SNIPPET_CHARS: usize = 160;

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
        0..SCHEMA_VERSION => {}
        newer if newer > SCHEMA_VERSION => bail!(
            "the database has the version {newer}, but this mh only knows {SCHEMA_VERSION}: \
             use a newer mh"
        ),
        other => bail!("the database has the unknown version {other}"),
    }
    if version < 1 {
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
    }
    if version < 2 {
        index_texts(&tx).context("cannot make the index of the texts")?;
    }
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    tx.commit().context("cannot make the tables")
}

/// Version 2: the texts that a search finds. `trigram` finds a word in the middle of a
/// sentence without spaces, which the other tokenizers do not.
///
/// The events from before get their texts here. This is the form that the messages had
/// in version 1, and it stays as it is when the events change later.
fn index_texts(tx: &rusqlite::Transaction<'_>) -> anyhow::Result<()> {
    tx.execute_batch(
        "CREATE VIRTUAL TABLE texts USING fts5(
             text, session UNINDEXED, seq UNINDEXED, tokenize = 'trigram'
         );",
    )?;
    // In the order of the writes: the search gives the newest first by this order.
    let mut old = tx.prepare(
        "SELECT session, seq, kind, json FROM events
         WHERE kind IN ('user_message', 'assistant_message') ORDER BY rowid",
    )?;
    let mut insert = tx.prepare("INSERT INTO texts (text, session, seq) VALUES (?1, ?2, ?3)")?;
    let mut rows = old.query([])?;
    while let Some(row) = rows.next()? {
        let (session, seq): (String, i64) = (row.get(0)?, row.get(1)?);
        let (kind, json): (String, String) = (row.get(2)?, row.get(3)?);
        // An event that cannot be read is not found by a search. It is still there.
        let Ok(json) = serde_json::from_str::<Value>(&json) else {
            continue;
        };
        let text = match kind.as_str() {
            "user_message" => json["input"]["text"].as_str().map(str::to_string),
            _ => json["content"].as_array().map(|blocks| {
                let texts = blocks.iter().filter(|block| block["type"] == "text");
                let texts = texts.filter_map(|block| block["text"].as_str());
                let texts: Vec<&str> = texts.filter(|text| !text.is_empty()).collect();
                texts.join("\n")
            }),
        };
        if let Some(text) = text.filter(|text| !text.trim().is_empty()) {
            insert.execute(params![text, session, seq])?;
        }
    }
    Ok(())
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
        let mut index =
            tx.prepare_cached("INSERT INTO texts (text, session, seq) VALUES (?1, ?2, ?3)")?;
        for (event, seq) in events.into_iter().zip(last + 1..) {
            insert.execute(params![
                session.as_str(),
                seq,
                at.0 as i64,
                event.kind,
                event.json.to_string()
            ])?;
            if let Some(text) = &event.text {
                index.execute(params![text, session.as_str(), seq])?;
            }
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

/// Removes all events of a session, and their texts.
pub fn delete(db: &mut Connection, session: &SessionId) -> anyhow::Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute("DELETE FROM texts WHERE session = ?1", [session.as_str()])?;
    tx.execute("DELETE FROM events WHERE session = ?1", [session.as_str()])?;
    Ok(tx.commit()?)
}

/// The words of a search: no word twice, and not more than a search can use.
fn words(text: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        // A text has no such characters, and the index cannot take all of them.
        let word: String = word.chars().filter(|c| !c.is_control()).collect();
        let is_known = words.iter().any(|known| known.eq_ignore_ascii_case(&word));
        if !word.is_empty() && !is_known && words.len() < MAX_WORDS {
            words.push(word);
        }
    }
    words
}

/// The part of `text` around the first place where one of the words is. The index
/// compares more characters as equal than this does, so a text can have no such place:
/// then it is the start of the text.
fn snippet(text: &str, words: &[String]) -> String {
    let fold = |c: char| c.to_lowercase().next().unwrap_or(c);
    let chars: Vec<char> = text.chars().collect();
    let folded: Vec<char> = chars.iter().copied().map(fold).collect();
    let place = |word: &String| {
        let word: Vec<char> = word.chars().map(fold).collect();
        folded.windows(word.len()).position(|part| part == word)
    };
    let first = words.iter().filter_map(place).min().unwrap_or(0);
    let start = first.saturating_sub(SNIPPET_BEFORE);
    let end = (start + SNIPPET_CHARS).min(chars.len());
    let part: String = chars[start..end].iter().collect();
    // One line, whatever the text looks like.
    let mut line = part.split_whitespace().collect::<Vec<_>>().join(" ");
    if start > 0 {
        line.insert(0, '\u{2026}');
    }
    if end < chars.len() {
        line.push('\u{2026}');
    }
    line
}

/// The events whose text has all the words, the newest first.
pub fn search(
    db: &Connection,
    text: &str,
    before: Option<u64>,
    limit: u32,
) -> anyhow::Result<Vec<Found>> {
    let words = words(text);
    if words.is_empty() {
        return Ok(Vec::new());
    }
    let is_indexed = |word: &&String| word.chars().count() >= INDEXED_CHARS;
    let (long, short): (Vec<&String>, Vec<&String>) = words.iter().partition(is_indexed);
    let mut conditions = Vec::new();
    let mut values: Vec<rusqlite::types::Value> = Vec::new();
    if !long.is_empty() {
        // In quotes a word is only text for the index, whatever characters it has.
        let quoted = |word: &&String| format!("\"{}\"", word.replace('"', "\"\""));
        let all = long.iter().map(quoted).collect::<Vec<_>>().join(" AND ");
        values.push(all.into());
        conditions.push(format!("texts MATCH ?{}", values.len()));
    }
    for word in short {
        let mut pattern = String::from("%");
        for c in word.chars() {
            if matches!(c, '%' | '_' | '\\') {
                pattern.push('\\');
            }
            pattern.push(c);
        }
        pattern.push('%');
        values.push(pattern.into());
        conditions.push(format!("texts.text LIKE ?{} ESCAPE '\\'", values.len()));
    }
    if let Some(before) = before {
        values.push(i64::try_from(before).unwrap_or(i64::MAX).into());
        conditions.push(format!("texts.rowid < ?{}", values.len()));
    }
    values.push(i64::from(limit).into());
    // `CROSS JOIN` keeps the order of the two tables: the texts first, then the one
    // event of each.
    let mut query = db.prepare_cached(&format!(
        "SELECT texts.rowid, texts.session, texts.seq, texts.text, e.at, e.kind
         FROM texts CROSS JOIN events e ON e.session = texts.session AND e.seq = texts.seq
         WHERE {} ORDER BY texts.rowid DESC LIMIT ?{}",
        conditions.join(" AND "),
        values.len()
    ))?;
    let rows = query.query_map(rusqlite::params_from_iter(values), |row| {
        let text: String = row.get(3)?;
        Ok(Found {
            place: row.get::<_, i64>(0)? as u64,
            session: SessionId(row.get(1)?),
            seq: row.get::<_, i64>(2)? as Seq,
            at: Timestamp(row.get::<_, i64>(4)? as u64),
            kind: row.get(5)?,
            snippet: snippet(&text, &words),
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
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
