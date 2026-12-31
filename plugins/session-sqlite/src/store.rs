use std::fs::File;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

use contract_session::{
    Committed, Found, NewEvent, Seq, SessionHead, SessionId, SessionStore, StoreError, StoredEvent,
};
use mh_core::async_trait;
use rusqlite::Connection;
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::db;

/// How many commits a slow receiver can be behind before it has to read the log again.
const WATCH_CAPACITY: usize = 1024;

enum Request {
    Append {
        session: SessionId,
        events: Vec<NewEvent>,
        reply: oneshot::Sender<Result<Vec<StoredEvent>, StoreError>>,
    },
    Delete {
        session: SessionId,
        reply: oneshot::Sender<Result<(), StoreError>>,
    },
    Stop,
}

pub struct Store {
    writer: mpsc::UnboundedSender<Request>,
    reader: Arc<Mutex<Connection>>,
    commits: broadcast::Sender<Committed>,
}

fn store_error(error: impl std::fmt::Display) -> StoreError {
    StoreError(format!("{error:#}"))
}

impl Store {
    /// Starts the writer thread. It holds `lock` until its last write is done, also when
    /// nobody waits for it any more. The returned future finishes the batches that were
    /// already handed in and ends the thread.
    pub fn start(
        writer: Connection,
        reader: Connection,
        lock: File,
    ) -> std::io::Result<(Self, impl Future<Output = ()> + Send + 'static)> {
        let (requests, inbox) = mpsc::unbounded_channel();
        let commits = broadcast::Sender::new(WATCH_CAPACITY);
        let announce = commits.clone();
        let thread = std::thread::Builder::new()
            .name("session-writer".into())
            .spawn(move || {
                write(writer, inbox, announce);
                drop(lock);
            })?;
        let stop = {
            let requests = requests.clone();
            async move {
                let _ = requests.send(Request::Stop);
                let joined = tokio::task::spawn_blocking(move || thread.join()).await;
                if !matches!(joined, Ok(Ok(()))) {
                    tracing::warn!("the thread that writes the session log panicked");
                }
            }
        };
        let store = Self {
            writer: requests,
            reader: Arc::new(Mutex::new(reader)),
            commits,
        };
        Ok((store, stop))
    }

    async fn query<T: Send + 'static>(
        &self,
        query: impl FnOnce(&Connection) -> anyhow::Result<T> + Send + 'static,
    ) -> Result<T, StoreError> {
        let reader = self.reader.clone();
        let run = move || query(&reader.lock().unwrap_or_else(PoisonError::into_inner));
        let result = tokio::task::spawn_blocking(run).await;
        result.map_err(store_error)?.map_err(store_error)
    }
}

fn write(
    mut db: Connection,
    mut inbox: mpsc::UnboundedReceiver<Request>,
    commits: broadcast::Sender<Committed>,
) {
    while let Some(request) = inbox.blocking_recv() {
        match request {
            Request::Append {
                session,
                events,
                reply,
            } => {
                let result = db::append(&mut db, &session, events).map_err(store_error);
                if let Ok([.., last]) = result.as_deref() {
                    // An error means that nobody watches.
                    let _ = commits.send(Committed {
                        session,
                        last_seq: last.seq,
                    });
                }
                // The caller may be gone. The batch stays.
                let _ = reply.send(result);
            }
            // In the order of the writes, so no batch from before comes after it.
            Request::Delete { session, reply } => {
                let _ = reply.send(db::delete(&mut db, &session).map_err(store_error));
            }
            Request::Stop => break,
        }
    }
}

#[async_trait]
impl SessionStore for Store {
    async fn append(
        &self,
        session: &SessionId,
        events: Vec<NewEvent>,
    ) -> Result<Vec<StoredEvent>, StoreError> {
        let (reply, result) = oneshot::channel();
        let request = Request::Append {
            session: session.clone(),
            events,
            reply,
        };
        let closed = || StoreError("the database is closed".into());
        self.writer.send(request).map_err(|_| closed())?;
        result.await.map_err(|_| closed())?
    }

    async fn read(
        &self,
        session: &SessionId,
        after: Seq,
        limit: u32,
    ) -> Result<Vec<StoredEvent>, StoreError> {
        let session = session.clone();
        self.query(move |reader| db::read(reader, &session, after, limit))
            .await
    }

    async fn read_kinds(&self, kinds: &[&str]) -> Result<Vec<StoredEvent>, StoreError> {
        let kinds: Vec<String> = kinds.iter().map(|kind| kind.to_string()).collect();
        self.query(move |reader| db::read_kinds(reader, &kinds))
            .await
    }

    async fn read_first(&self, kind: &str) -> Result<Vec<StoredEvent>, StoreError> {
        let kind = kind.to_string();
        self.query(move |reader| db::read_first(reader, &kind))
            .await
    }

    async fn heads(&self) -> Result<Vec<SessionHead>, StoreError> {
        self.query(db::heads).await
    }

    async fn search(
        &self,
        words: &str,
        before: Option<u64>,
        limit: u32,
    ) -> Result<Vec<Found>, StoreError> {
        let words = words.to_string();
        self.query(move |reader| db::search(reader, &words, before, limit))
            .await
    }

    async fn delete(&self, session: &SessionId) -> Result<(), StoreError> {
        let (reply, result) = oneshot::channel();
        let request = Request::Delete {
            session: session.clone(),
            reply,
        };
        let closed = || StoreError("the database is closed".into());
        self.writer.send(request).map_err(|_| closed())?;
        result.await.map_err(|_| closed())?
    }

    fn watch(&self) -> broadcast::Receiver<Committed> {
        self.commits.subscribe()
    }
}
