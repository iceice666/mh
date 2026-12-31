use std::path::Path;
use std::sync::{Arc, Mutex};

use contract_session::{Found, NewEvent, SessionId, SessionStore};
use mh_core::{Context, Manifest, Plugin, PluginState, Runtime, async_trait};
use serde_json::json;
use session_sqlite::SessionSqlite;

type Cell = Arc<Mutex<Option<Arc<dyn SessionStore>>>>;

/// Gives the store to the test.
struct Probe(Cell);

#[async_trait]
impl Plugin for Probe {
    fn manifest(&self) -> Manifest {
        Manifest::new("probe").requires::<dyn SessionStore>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        *self.0.lock().unwrap() = Some(ctx.require::<dyn SessionStore>()?);
        let cell = self.0.clone();
        ctx.effect(async move { drop(cell.lock().unwrap().take()) })?;
        Ok(())
    }
}

async fn open(dir: &Path) -> (Runtime, Arc<dyn SessionStore>) {
    let cell = Cell::default();
    let runtime = Runtime::new();
    let plugin = SessionSqlite::new(dir.to_path_buf());
    runtime.add(Arc::new(plugin)).unwrap();
    runtime.add(Arc::new(Probe(cell.clone()))).unwrap();
    runtime.start().await.unwrap();
    let store = cell.lock().unwrap().clone();
    (runtime, store.expect("the store is there"))
}

fn events(kinds: &[&str]) -> Vec<NewEvent> {
    let event = |(i, kind): (usize, &&str)| NewEvent {
        kind: kind.to_string(),
        json: json!({"i": i}),
        text: None,
    };
    kinds.iter().enumerate().map(event).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_log_is_numbered_per_session_and_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (SessionId::new("a"), SessionId::new("b"));
    let (runtime, store) = open(dir.path()).await;
    let mut commits = store.watch();
    store.append(&a, events(&["x", "y"])).await.unwrap();
    store.append(&b, events(&["y"])).await.unwrap();
    let third = store.append(&a, events(&["y", "z"])).await.unwrap();
    assert_eq!(third.iter().map(|e| e.seq).collect::<Vec<_>>(), [3, 4]);
    // The commits were announced before `append` returned.
    let seen: Vec<_> = std::iter::from_fn(|| commits.try_recv().ok())
        .map(|c| (c.session.0, c.last_seq))
        .collect();
    assert_eq!(seen, [("a".into(), 2), ("b".into(), 1), ("a".into(), 4)]);
    drop(store);
    runtime.shutdown().await;

    let (runtime, store) = open(dir.path()).await;
    let all = store.read(&a, 0, 100).await.unwrap();
    assert_eq!(all.len(), 4);
    assert_eq!(all[2], third[0]);
    assert_eq!(store.read(&a, 1, 2).await.unwrap(), all[1..3]);
    assert!(store.read(&a, u64::MAX, 1).await.unwrap().is_empty());

    let places = |found: Vec<contract_session::StoredEvent>| {
        let place = |e: contract_session::StoredEvent| (e.session.0, e.seq);
        found.into_iter().map(place).collect::<Vec<_>>()
    };
    let kinds = places(store.read_kinds(&["x", "z"]).await.unwrap());
    assert_eq!(kinds, [("a".into(), 1), ("a".into(), 4)]);
    let first = places(store.read_first("y").await.unwrap());
    assert_eq!(first, [("a".into(), 2), ("b".into(), 1)]);
    let heads = store.heads().await.unwrap();
    assert_eq!(heads.len(), 2);
    assert_eq!((heads[0].last_seq, heads[1].last_seq), (4, 1));
    assert_eq!(heads[0].updated_at, all[3].at);
    drop(store);
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_session_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (SessionId::new("a"), SessionId::new("b"));
    let (runtime, store) = open(dir.path()).await;
    store.append(&a, events(&["x", "y"])).await.unwrap();
    store.append(&b, events(&["x"])).await.unwrap();
    store.delete(&a).await.unwrap();
    // Twice, and for a session that never was, is not an error.
    store.delete(&a).await.unwrap();
    store.delete(&SessionId::new("none")).await.unwrap();
    drop(store);
    runtime.shutdown().await;

    // Also after a restart.
    let (runtime, store) = open(dir.path()).await;
    assert!(store.read(&a, 0, 9).await.unwrap().is_empty());
    assert_eq!(store.read(&b, 0, 9).await.unwrap().len(), 1);
    let heads = store.heads().await.unwrap();
    assert_eq!(heads.len(), 1);
    assert_eq!(heads[0].session, b);
    assert_eq!(store.read_kinds(&["x", "y"]).await.unwrap().len(), 1);
    assert_eq!(store.read_first("x").await.unwrap().len(), 1);
    drop(store);
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_data_directory_has_one_user() {
    let dir = tempfile::tempdir().unwrap();
    let (first, store) = open(dir.path()).await;

    // flock counts per open file, so a second plugin in this process is refused too.
    let second = Runtime::new();
    let plugin = SessionSqlite::new(dir.path().to_path_buf());
    second.add(Arc::new(plugin)).unwrap();
    second.start().await.unwrap();
    let status = second.status().remove(0);
    assert_eq!(status.state, PluginState::Failed);
    let error = status.error.unwrap();
    assert!(error.contains(&std::process::id().to_string()), "{error}");

    // The first one still works, and the lock is free after it.
    let session = SessionId::new("a");
    store.append(&session, events(&["x"])).await.unwrap();
    drop(store);
    first.shutdown().await;
    second.enable("session-sqlite").await.unwrap();
    assert_eq!(second.status()[0].state, PluginState::Active);
    second.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_written_can_be_read() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let (runtime, store) = open(dir.path()).await;
    let session = SessionId::new("a");
    let nested = |depth: usize| NewEvent {
        kind: "x".into(),
        json: (0..depth).fold(json!(1), |inner, _| json!([inner])),
        text: None,
    };
    store.append(&session, vec![nested(100)]).await.unwrap();
    let batch = vec![nested(1), nested(102)];
    assert!(store.append(&session, batch).await.is_err());
    assert_eq!(store.read(&session, 0, 9).await.unwrap().len(), 1);
    for file in ["sessions.db", "sessions.db-wal", "sessions.lock"] {
        let mode = std::fs::metadata(dir.path().join(file)).unwrap();
        assert_eq!(mode.permissions().mode() & 0o777, 0o600, "{file}");
    }
    drop(store);
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newer_database_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (runtime, store) = open(dir.path()).await;
    drop(store);
    runtime.shutdown().await;
    let db = rusqlite::Connection::open(dir.path().join("sessions.db")).unwrap();
    db.pragma_update(None, "user_version", 99).unwrap();
    drop(db);

    let runtime = Runtime::new();
    let plugin = SessionSqlite::new(dir.path().to_path_buf());
    runtime.add(Arc::new(plugin)).unwrap();
    runtime.start().await.unwrap();
    let error = runtime.status().remove(0).error.unwrap();
    assert!(error.contains("version 99"), "{error}");
    runtime.shutdown().await;
}

fn said(text: &str) -> NewEvent {
    NewEvent {
        kind: "said".into(),
        json: json!({}),
        text: Some(text.to_string()),
    }
}

/// The session and the `seq` of what a search found.
fn places(found: &[Found]) -> Vec<(&str, u64)> {
    found.iter().map(|f| (f.session.as_str(), f.seq)).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_search_finds_the_words_of_a_text() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (SessionId::new("a"), SessionId::new("b"));
    let (runtime, store) = open(dir.path()).await;
    let long = format!(
        "{} the needle is far inside {}",
        "x ".repeat(300),
        "y ".repeat(300)
    );
    let first = vec![
        said("The parser reads a Token at a time."),
        events(&["x"]).remove(0),
    ];
    store.append(&a, first).await.unwrap();
    store
        .append(&b, vec![said("搜尋對話的內容，找得到中間的詞")])
        .await
        .unwrap();
    store
        .append(&a, vec![said("100% of the tokens, a_b and \"quotes\"")])
        .await
        .unwrap();
    store.append(&b, vec![said(&long)]).await.unwrap();
    let find = async |words: &str| store.search(words, None, 50).await.unwrap();

    // The newest first. Upper and lower case are the same, and a word is found inside
    // a longer one.
    assert_eq!(places(&find("token").await), [("a", 3), ("a", 1)]);
    assert_eq!(places(&find("TOKENS").await), [("a", 3)]);
    // All the words, in any order.
    assert_eq!(places(&find("time parser").await), [("a", 1)]);
    assert!(find("parser quotes").await.is_empty());
    // A sentence without spaces, and a word of two characters in it.
    assert_eq!(places(&find("中間的詞").await), [("b", 1)]);
    assert_eq!(places(&find("對話").await), [("b", 1)]);
    assert_eq!(places(&find("at").await), [("a", 1)]);
    // The characters that mean something to SQLite are only characters here.
    assert_eq!(places(&find("100%").await), [("a", 3)]);
    assert_eq!(places(&find("a_b").await), [("a", 3)]);
    assert_eq!(places(&find("\"quotes\"").await), [("a", 3)]);
    assert!(find("%").await.len() == 1 && find("_").await.len() == 1);
    assert!(find("0_").await.is_empty());
    assert!(find("tok* OR").await.is_empty());
    assert!(find("  ").await.is_empty());
    // An event without a text is not found, whatever is in it.
    assert!(find("x").await.iter().all(|f| f.kind == "said"));

    // The snippet is one line around the word, not the whole text.
    let found = find("needle").await;
    let snippet = &found[0].snippet;
    assert!(snippet.contains("the needle is far inside"), "{snippet}");
    assert!(snippet.starts_with('\u{2026}') && snippet.ends_with('\u{2026}'));
    assert!(snippet.chars().count() < 200, "{snippet}");
    assert_eq!(
        find("parser").await[0].snippet,
        "The parser reads a Token at a time."
    );

    // Page by page.
    let page = store.search("e", None, 2).await.unwrap();
    assert_eq!(places(&page), [("b", 2), ("a", 3)]);
    let next = store.search("e", Some(page[1].place), 2).await.unwrap();
    assert_eq!(places(&next), [("a", 1)]);
    let page = store.search("token", None, 1).await.unwrap();
    let next = store.search("token", Some(page[0].place), 1).await.unwrap();
    assert_eq!(places(&next), [("a", 1)]);

    // It is there after a restart, and a deleted session is not found any more.
    drop(store);
    runtime.shutdown().await;
    let (runtime, store) = open(dir.path()).await;
    assert_eq!(
        places(&store.search("token", None, 50).await.unwrap()).len(),
        2
    );
    store.delete(&a).await.unwrap();
    assert!(store.search("token", None, 50).await.unwrap().is_empty());
    assert!(store.search("at", None, 50).await.unwrap().is_empty());
    assert_eq!(
        places(&store.search("對話", None, 50).await.unwrap()),
        [("b", 1)]
    );
    drop(store);
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_older_database_gets_the_index() {
    let dir = tempfile::tempdir().unwrap();
    // The tables of version 1, with messages in the form of that time.
    let db = rusqlite::Connection::open(dir.path().join("sessions.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE events (
             session TEXT NOT NULL,
             seq     INTEGER NOT NULL,
             at      INTEGER NOT NULL,
             kind    TEXT NOT NULL,
             json    TEXT NOT NULL,
             PRIMARY KEY (session, seq)
         );
         CREATE INDEX events_by_kind ON events (kind, session, seq);
         PRAGMA user_version = 1;",
    )
    .unwrap();
    let old = [
        ("session_created", json!({"cwd": "/work/words"})),
        (
            "user_message",
            json!({"input": {"text": "Where are the old words?"}}),
        ),
        (
            "assistant_message",
            json!({"turn": "t", "reply": 0, "content": [
                {"type": "reasoning", "data": {}, "summary": "hidden words"},
                {"type": "text", "text": "They are"},
                {"type": "tool_call", "id": "1", "name": "words", "arguments": "{}"},
                {"type": "text", "text": "in the index."},
            ]}),
        ),
        (
            "assistant_message",
            json!({"turn": "t", "reply": 1, "content": []}),
        ),
        ("tool_result", json!({"output": "words"})),
    ];
    for (seq, (kind, json)) in old.iter().enumerate() {
        db.execute(
            "INSERT INTO events (session, seq, at, kind, json) VALUES ('a', ?1, 7, ?2, ?3)",
            rusqlite::params![seq as i64 + 1, kind, json.to_string()],
        )
        .unwrap();
    }
    drop(db);

    let (runtime, store) = open(dir.path()).await;
    let found = store.search("words", None, 50).await.unwrap();
    assert_eq!(places(&found), [("a", 2)]);
    assert_eq!(found[0].kind, "user_message");
    assert_eq!(found[0].at.0, 7);
    let found = store.search("index they", None, 50).await.unwrap();
    assert_eq!(places(&found), [("a", 3)]);
    assert_eq!(found[0].snippet, "They are in the index.");
    // New texts go into the same index, and the log is as it was.
    let a = SessionId::new("a");
    store.append(&a, vec![said("new words")]).await.unwrap();
    let found = store.search("words", None, 50).await.unwrap();
    assert_eq!(places(&found), [("a", 6), ("a", 2)]);
    assert_eq!(store.read(&a, 0, 9).await.unwrap().len(), 6);
    drop(store);
    runtime.shutdown().await;

    // The second start has nothing to do.
    let (runtime, store) = open(dir.path()).await;
    assert_eq!(store.search("words", None, 50).await.unwrap().len(), 2);
    drop(store);
    runtime.shutdown().await;
}

/// Not a test: it prints how long a search takes in a large log. Run it with
/// `cargo test -p session-sqlite --release -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement"]
async fn how_long_a_search_takes() {
    use std::time::Instant;
    const TEXTS: usize = 100_000;
    let dir = tempfile::tempdir().unwrap();
    let (runtime, store) = open(dir.path()).await;
    // Texts of about 600 bytes, half of them without spaces between the words.
    let words = [
        "parser", "token", "limit", "燈塔", "對話", "buffer", "heron", "內容",
    ];
    let text = |n: usize| {
        let pick = |i: usize| words[(n * 7 + i * 13) % words.len()];
        let all: Vec<&str> = (0..80).map(pick).collect();
        let joined = all.join(if n.is_multiple_of(2) { " " } else { "" });
        format!("{joined} number{n}")
    };
    let start = Instant::now();
    for batch in 0..TEXTS / 100 {
        let session = SessionId::new(format!("s{}", batch % 500));
        let events = (0..100).map(|i| said(&text(batch * 100 + i))).collect();
        store.append(&session, events).await.unwrap();
    }
    println!("{TEXTS} texts written in {:?}", start.elapsed());
    let size = |name: &str| std::fs::metadata(dir.path().join(name)).map_or(0, |file| file.len());
    println!(
        "the database has {} MB",
        (size("sessions.db") + size("sessions.db-wal")) >> 20
    );
    for words in [
        "number77777",
        "heron parser",
        "燈塔對話內容",
        "對話",
        "r7",
        "zz",
    ] {
        let start = Instant::now();
        let found = store.search(words, None, 50).await.unwrap();
        println!("`{words}`: {} found in {:?}", found.len(), start.elapsed());
    }
    let start = Instant::now();
    store.delete(&SessionId::new("s7")).await.unwrap();
    println!("a session with 200 texts deleted in {:?}", start.elapsed());
    drop(store);
    runtime.shutdown().await;

    // The same texts as a database of version 1, which gets the index at the start.
    let db = rusqlite::Connection::open(dir.path().join("sessions.db")).unwrap();
    db.execute_batch("DROP TABLE texts; PRAGMA user_version = 1;")
        .unwrap();
    let message = "UPDATE events SET kind = 'user_message', json = json_object('input', \
                   json_object('text', 'old ' || session || ' ' || seq || ' ' || hex(randomblob(280))))";
    db.execute_batch(message).unwrap();
    drop(db);
    let start = Instant::now();
    let (runtime, store) = open(dir.path()).await;
    println!(
        "the index for {TEXTS} old messages made in {:?}",
        start.elapsed()
    );
    assert_eq!(store.search("old s3 17", None, 50).await.unwrap().len(), 50);
    drop(store);
    runtime.shutdown().await;
}
