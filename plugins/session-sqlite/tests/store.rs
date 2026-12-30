use std::path::Path;
use std::sync::{Arc, Mutex};

use contract_session::{NewEvent, SessionId, SessionStore};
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
