//! Probe for step 2a: the session event log on SQLite and the data directory
//! lock.
//!
//!   cargo run --release --manifest-path probes/session-log/Cargo.toml
//!
//! The program starts copies of itself for the scenarios that need a second
//! process or a process to kill.

mod lock;
mod store;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lock::Acquire;
use store::{Event, Mode, Store};
use tokio::sync::broadcast::error::RecvError;

static FAILED: AtomicUsize = AtomicUsize::new(0);
static CHECKS: AtomicUsize = AtomicUsize::new(0);

fn check(name: &str, ok: bool, detail: impl AsRef<str>) {
    CHECKS.fetch_add(1, Ordering::Relaxed);
    if !ok {
        FAILED.fetch_add(1, Ordering::Relaxed);
    }
    println!(
        "  [{}] {name}: {}",
        if ok { "ok" } else { "FAIL" },
        detail.as_ref()
    );
}

fn note(text: impl AsRef<str>) {
    println!("  [--] {}", text.as_ref());
}

struct Rng(u64);

impl Rng {
    fn new() -> Rng {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        Rng(0x9E37_79B9_7F4A_7C15 ^ u64::from(nanos) ^ (u64::from(std::process::id()) << 32))
    }

    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

fn ms(d: Duration) -> String {
    format!("{:.2} ms", d.as_secs_f64() * 1000.0)
}

/// Median, 95th percentile and maximum.
fn spread(samples: &mut [Duration]) -> String {
    samples.sort();
    let at = |q: f64| samples[((samples.len() - 1) as f64 * q) as usize];
    format!(
        "median {}, p95 {}, max {}",
        ms(at(0.5)),
        ms(at(0.95)),
        ms(samples[samples.len() - 1])
    )
}

fn batch(id: i64, count: usize, pad: usize) -> Vec<Event> {
    let pad = "x".repeat(pad);
    (0..count)
        .map(|i| Event {
            kind: "probe".into(),
            json: format!(r#"{{"batch":{id},"i":{i},"n":{count},"pad":"{pad}"}}"#),
        })
        .collect()
}

/// Problems in the log: a session whose `seq` values are not 1..n, and a batch
/// that is only partly there.
fn log_problems(conn: &rusqlite::Connection) -> (i64, i64) {
    let bad_seq: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM (SELECT session FROM events GROUP BY session
               HAVING MIN(seq) != 1 OR MAX(seq) != COUNT(*))",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let partial: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM (SELECT json_extract(json, '$.batch') AS b FROM events GROUP BY b
               HAVING COUNT(*) != MAX(json_extract(json, '$.n')))",
            [],
            |r| r.get(0),
        )
        .unwrap();
    (bad_seq, partial)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("child-writer") => child_writer(
            Path::new(&args[2]),
            Mode::parse(&args[3]),
            args[4].parse().unwrap(),
        ),
        Some("child-holder") => child_holder(Path::new(&args[2]), args[3] == "with-child"),
        Some("child-contender") => child_contender(Path::new(&args[2])),
        _ => run_all(),
    }
}

fn run_all() {
    let dir = std::env::temp_dir().join(format!("mh-probe-session-log-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    println!(
        "SQLite {} through rusqlite, data in {}",
        rusqlite::version(),
        dir.display()
    );

    commit_latency(&dir);
    from_tokio(&dir);
    concurrent_sessions(&dir);
    cancelled_appends(&dir);
    subscribe_handoff(&dir);
    crash(&dir);
    file_lock(&dir);
    sqlite_exclusive(&dir);

    std::fs::remove_dir_all(&dir).ok();
    let failed = FAILED.load(Ordering::Relaxed);
    println!(
        "\n{} checks, {} failed",
        CHECKS.load(Ordering::Relaxed),
        failed
    );
    std::process::exit(if failed == 0 { 0 } else { 1 });
}

// ---------------------------------------------------------------------------

fn commit_latency(dir: &Path) {
    println!("\n1. Time for one commit");
    for mode in [Mode::WAL_FULL, Mode::WAL_NORMAL, Mode::DELETE_FULL] {
        let mut conn = store::open(&dir.join(format!("latency-{}.db", mode.name())), mode).unwrap();
        let mut samples = Vec::new();
        for i in 0..400 {
            let events = batch(i, 2, 1024);
            let start = Instant::now();
            store::append(&mut conn, "s", &events).unwrap();
            samples.push(start.elapsed());
        }
        note(format!(
            "{:<12} 2 events of 1 KB: {}",
            mode.name(),
            spread(&mut samples)
        ));
    }
    if cfg!(target_os = "macos") {
        // `fsync` on macOS leaves the data in the cache of the drive.
        // `F_FULLFSYNC` waits until the drive has written it.
        let mut conn = store::open(&dir.join("latency-fullfsync.db"), Mode::WAL_FULL).unwrap();
        conn.pragma_update(None, "fullfsync", true).unwrap();
        let mut samples = Vec::new();
        for i in 0..400 {
            let events = batch(i, 2, 1024);
            let start = Instant::now();
            store::append(&mut conn, "s", &events).unwrap();
            samples.push(start.elapsed());
        }
        note(format!(
            "wal-full     the same with fullfsync: {}",
            spread(&mut samples)
        ));
    }
    // The largest single event the spec allows is a 4 MB prompt.
    let mut conn = store::open(&dir.join("latency-big.db"), Mode::WAL_FULL).unwrap();
    let mut samples = Vec::new();
    for i in 0..20 {
        let events = batch(i, 1, 4 * 1024 * 1024);
        let start = Instant::now();
        store::append(&mut conn, "s", &events).unwrap();
        samples.push(start.elapsed());
    }
    note(format!(
        "wal-full     1 event of 4 MB:  {}",
        spread(&mut samples)
    ));
}

/// How much an append delays other work on the same async thread.
fn from_tokio(dir: &Path) {
    println!("\n2. Appends from tokio, single-threaded runtime, 300 appends one after another");
    for which in 0..4 {
        let conn = store::open(&dir.join(format!("tokio-{which}.db")), Mode::WAL_FULL).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        rt.block_on(async {
            let store = match which {
                0 => Store::thread(conn, 16),
                1 => Store::blocking(conn),
                _ => Store::inline(conn),
            };
            let stop = Arc::new(AtomicBool::new(false));
            let ticker = tokio::spawn({
                let stop = stop.clone();
                async move {
                    let mut late = Vec::new();
                    while !stop.load(Ordering::Relaxed) {
                        let start = Instant::now();
                        tokio::time::sleep(Duration::from_millis(1)).await;
                        late.push(start.elapsed().saturating_sub(Duration::from_millis(1)));
                    }
                    late
                }
            });
            let start = Instant::now();
            for i in 0..300 {
                if which == 3 {
                    // No append at all: what the timer does on an idle thread.
                    tokio::time::sleep(Duration::from_micros(500)).await;
                    continue;
                }
                let events = if which == 2 && i % 30 == 0 {
                    batch(i, 1, 4 * 1024 * 1024)
                } else {
                    batch(i, 2, 1024)
                };
                store.append("s".into(), events).await.unwrap();
                tokio::task::yield_now().await;
            }
            let total = start.elapsed();
            stop.store(true, Ordering::Relaxed);
            let mut late = ticker.await.unwrap();
            note(format!(
                "{:<18} total {}, a 1 ms timer on the same thread fires late by: {}",
                match which {
                    3 => "no appends",
                    2 => "inline, 10 of 4 MB",
                    _ => store.name(),
                },
                ms(total),
                spread(&mut late)
            ));
        });
    }
}

fn concurrent_sessions(dir: &Path) {
    println!("\n3. 8 sessions, 16 tasks each, 50 appends per task, 4 worker threads");
    for which in 0..2 {
        let path = dir.join(format!("concurrent-{which}.db"));
        let conn = store::open(&path, Mode::WAL_FULL).unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_time()
            .build()
            .unwrap();
        let (name, total) = rt.block_on(async {
            let store = if which == 0 {
                Store::thread(conn, 16)
            } else {
                Store::blocking(conn)
            };
            let next_batch = Arc::new(AtomicI64::new(0));
            let start = Instant::now();
            let mut tasks = Vec::new();
            for session in 0..8 {
                for _ in 0..16 {
                    let store = store.clone();
                    let next_batch = next_batch.clone();
                    tasks.push(tokio::spawn(async move {
                        for _ in 0..50 {
                            let id = next_batch.fetch_add(1, Ordering::Relaxed);
                            store
                                .append(format!("s{session}"), batch(id, 2, 256))
                                .await
                                .unwrap();
                        }
                    }));
                }
            }
            for t in tasks {
                t.await.unwrap();
            }
            (store.name(), start.elapsed())
        });
        let conn = store::open_reader(&path).unwrap();
        let rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
            .unwrap();
        let (bad_seq, partial) = log_problems(&conn);
        check(
            &format!("{name}: every session has seq 1..n"),
            bad_seq == 0 && partial == 0 && rows == 8 * 16 * 50 * 2,
            format!(
                "{rows} events, {:.0} commits per second",
                6400.0 / total.as_secs_f64()
            ),
        );
    }
}

/// The caller stops waiting. The batch must be all there or not there at all.
fn cancelled_appends(dir: &Path) {
    println!("\n4. The caller is cancelled while its append is in flight");
    for which in 0..2 {
        let path = dir.join(format!("cancel-{which}.db"));
        let conn = store::open(&path, Mode::WAL_FULL).unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_time()
            .build()
            .unwrap();
        let name = rt.block_on(async {
            let store = if which == 0 {
                Store::thread(conn, 16)
            } else {
                Store::blocking(conn)
            };
            for id in 0..400 {
                let task = tokio::spawn({
                    let store = store.clone();
                    async move { store.append("s".into(), batch(id, 3, 256)).await }
                });
                for _ in 0..(id % 4) {
                    tokio::task::yield_now().await;
                }
                if id % 7 == 0 {
                    tokio::time::sleep(Duration::from_micros(300)).await;
                }
                task.abort();
            }
            // One append that is not cancelled, to wait for everything before it.
            store.append("s".into(), batch(400, 3, 256)).await.unwrap();
            store.name()
        });
        let conn = store::open_reader(&path).unwrap();
        let batches: i64 = conn
            .query_row(
                "SELECT COUNT(DISTINCT json_extract(json, '$.batch')) FROM events",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let (bad_seq, partial) = log_problems(&conn);
        check(
            &format!("{name}: no partial batch, no hole in seq"),
            bad_seq == 0 && partial == 0,
            format!(
                "{} of 400 cancelled appends were committed anyway",
                batches - 1
            ),
        );
    }
}

/// A subscriber reads the old events from the database and the new ones from
/// the writer. Counts the subscribers that did not get every `seq` once.
fn subscribe_handoff(dir: &Path) {
    println!("\n5. Subscribe from a cursor while the writer is appending");
    const TOTAL: i64 = 6000;
    for (label, tail_first, capacity) in [
        ("tail first, then the database", true, 16384),
        ("database first, then the tail", false, 16384),
        ("tail first, tail holds only 8 events", true, 8),
    ] {
        let path = dir.join(format!("subscribe-{}-{capacity}.db", u8::from(tail_first)));
        let conn = store::open(&path, Mode::WAL_NORMAL).unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_time()
            .build()
            .unwrap();
        let (wrong, lagged, reread) = rt.block_on(async {
            let store = Store::thread(conn, capacity);
            let writer = tokio::spawn({
                let store = store.clone();
                async move {
                    for id in 0..TOTAL / 2 {
                        store.append("s".into(), batch(id, 2, 64)).await.unwrap();
                    }
                }
            });
            let mut subscribers = Vec::new();
            let mut rng = Rng::new();
            for _ in 0..120 {
                tokio::time::sleep(Duration::from_micros(200 + rng.below(3000))).await;
                let store = store.clone();
                let path = path.clone();
                subscribers.push(tokio::spawn(async move {
                    subscribe(&store, &path, tail_first, TOTAL).await
                }));
            }
            writer.await.unwrap();
            let (mut wrong, mut lagged, mut reread) = (0, 0, 0);
            for s in subscribers {
                let r = s.await.unwrap();
                wrong += usize::from(!r.complete);
                lagged += r.lagged;
                reread += r.reread;
            }
            (wrong, lagged, reread)
        });
        let detail = format!(
            "{wrong} of 120 subscribers missed or repeated an event; the tail overflowed {lagged} times, {reread} events were read again from the database"
        );
        if tail_first {
            check(label, wrong == 0, detail);
        } else {
            note(format!("{label}: {detail}"));
        }
    }
}

struct Subscribed {
    complete: bool,
    lagged: usize,
    reread: usize,
}

async fn subscribe(store: &Store, path: &Path, tail_first: bool, total: i64) -> Subscribed {
    let read = |after: i64| {
        let path = path.to_path_buf();
        async move {
            tokio::task::spawn_blocking(move || {
                let conn = store::open_reader(&path).unwrap();
                store::read_after(&conn, "s", after).unwrap()
            })
            .await
            .unwrap()
        }
    };
    let mut seen: Vec<i64> = Vec::new();
    let mut result = Subscribed {
        complete: false,
        lagged: 0,
        reread: 0,
    };
    let mut tail;
    if tail_first {
        tail = store.tail();
        seen.extend(read(0).await);
    } else {
        seen.extend(read(0).await);
        // Widen the window a little, as a slow reader would.
        tokio::task::yield_now().await;
        tail = store.tail();
    }
    let mut last = seen.last().copied().unwrap_or(0);
    while last < total {
        match tokio::time::timeout(Duration::from_secs(5), tail.recv()).await {
            Ok(Ok(c)) => {
                // Already delivered from the database.
                if &*c.session != "s" || c.seq <= last {
                    continue;
                }
                seen.push(c.seq);
                last = c.seq;
            }
            Ok(Err(RecvError::Lagged(_))) => {
                result.lagged += 1;
                let rows = read(last).await;
                result.reread += rows.len();
                if let Some(&l) = rows.last() {
                    last = l;
                }
                seen.extend(rows);
            }
            Ok(Err(RecvError::Closed)) | Err(_) => break,
        }
    }
    result.complete =
        seen.len() as i64 == total && seen.iter().enumerate().all(|(i, &s)| s == i as i64 + 1);
    result
}

// ---------------------------------------------------------------------------

/// Appends batches for ever and reports each one after its commit returned.
fn child_writer(path: &Path, mode: Mode, pad: usize) {
    let mut conn = store::open(path, mode).unwrap();
    let mut id: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(json_extract(json, '$.batch')), -1) + 1 FROM events",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let mut out = std::io::stdout().lock();
    loop {
        let events = batch(id, 2 + (id % 4) as usize, pad);
        store::append(&mut conn, &format!("s{}", id % 3), &events).unwrap();
        writeln!(out, "acked {id}").unwrap();
        out.flush().unwrap();
        id += 1;
    }
}

fn spawn_self(args: &[&str]) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap()
}

/// Starts a writer, kills it after `delay` past its first commit, and returns
/// the last batch that the writer reported.
fn run_and_kill(path: &Path, mode: Mode, pad: usize, delay: Duration) -> i64 {
    let mut child = spawn_self(&[
        "child-writer",
        path.to_str().unwrap(),
        mode.name(),
        &pad.to_string(),
    ]);
    let stdout = child.stdout.take().unwrap();
    let acked = Arc::new(AtomicI64::new(-1));
    let started = Arc::new(AtomicBool::new(false));
    let reader = std::thread::spawn({
        let (acked, started) = (acked.clone(), started.clone());
        move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Some(id) = line.strip_prefix("acked ") {
                    acked.store(id.parse().unwrap(), Ordering::SeqCst);
                    started.store(true, Ordering::SeqCst);
                }
            }
        }
    });
    while !started.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_micros(200));
    }
    std::thread::sleep(delay);
    child.kill().unwrap();
    child.wait().unwrap();
    reader.join().unwrap();
    acked.load(Ordering::SeqCst)
}

fn crash(dir: &Path) {
    println!("\n6. kill -9 while the writer is appending, 25 times on the same database");
    let mut rng = Rng::new();
    for (mode, pad) in [
        (Mode::WAL_FULL, 256),
        (Mode::WAL_NORMAL, 256),
        (Mode::WAL_FULL, 200 * 1024),
        (Mode::WAL_NORMAL, 200 * 1024),
        (Mode::DELETE_FULL, 200 * 1024),
        (Mode::WAL_FULL_EXCL, 200 * 1024),
    ] {
        let path = dir.join(format!("crash-{}-{pad}.db", mode.name()));
        let (mut lost, mut partial_total, mut bad_seq_total, mut corrupt, mut gaps) =
            (0, 0, 0, 0, 0);
        let mut reopen = Vec::new();
        let mut batches = 0;
        for _ in 0..25 {
            let acked = run_and_kill(
                &path,
                mode,
                pad,
                Duration::from_micros(2000 + rng.below(60_000)),
            );
            let start = Instant::now();
            let conn = store::open(&path, mode).unwrap();
            let max: i64 = conn
                .query_row(
                    "SELECT COALESCE(MAX(json_extract(json, '$.batch')), -1) FROM events",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            reopen.push(start.elapsed());
            let distinct: i64 = conn
                .query_row(
                    "SELECT COUNT(DISTINCT json_extract(json, '$.batch')) FROM events",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let integrity: String = conn
                .query_row("PRAGMA integrity_check", [], |r| r.get(0))
                .unwrap();
            let (bad_seq, partial) = log_problems(&conn);
            lost += i64::from(acked > max);
            gaps += i64::from(distinct != max + 1);
            partial_total += partial;
            bad_seq_total += bad_seq;
            corrupt += i64::from(integrity != "ok");
            batches = max + 1;
        }
        check(
            &format!(
                "{}, events of {}",
                mode.name(),
                if pad < 1024 {
                    "300 bytes".to_string()
                } else {
                    format!("{} KB", pad / 1024)
                }
            ),
            lost == 0 && partial_total == 0 && bad_seq_total == 0 && corrupt == 0 && gaps == 0,
            format!(
                "{batches} batches survive; lost after ack {lost}, partial {partial_total}, missing {gaps}, bad seq {bad_seq_total}, corrupt {corrupt}; reopen {}",
                spread(&mut reopen)
            ),
        );
    }
    note("Only the process was killed. A power failure was not tested.");
}

// ---------------------------------------------------------------------------

fn child_holder(lock_path: &Path, with_child: bool) {
    let me = std::process::id().to_string();
    let Acquire::Held(_file) = lock::acquire(lock_path, &me, Duration::ZERO).unwrap() else {
        println!("busy");
        return;
    };
    let grandchild = if with_child {
        // The way `tool-shell` will start commands.
        let c = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        c.id().to_string()
    } else {
        "-".into()
    };
    println!("locked {me} {grandchild}");
    std::io::stdout().flush().unwrap();
    std::thread::sleep(Duration::from_secs(600));
}

fn child_contender(lock_path: &Path) {
    let start = Instant::now();
    match lock::acquire(lock_path, &std::process::id().to_string(), Duration::ZERO).unwrap() {
        Acquire::Held(_) => println!("held - {}", start.elapsed().as_micros()),
        Acquire::Busy(text) => println!("busy {text} {}", start.elapsed().as_micros()),
    }
}

fn first_line(child: &mut Child) -> String {
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap())
        .read_line(&mut line)
        .unwrap();
    line.trim().to_string()
}

fn file_lock(dir: &Path) {
    println!("\n7. The data directory lock: flock on one file, the pid of the holder in the file");
    let path = dir.join("lock");
    let path_str = path.to_str().unwrap();

    let mut holder = spawn_self(&["child-holder", path_str, "alone"]);
    let line = first_line(&mut holder);
    let holder_pid = holder.id().to_string();
    check(
        "first process takes the lock",
        line.starts_with("locked "),
        &line,
    );

    let mut contender = spawn_self(&["child-contender", path_str]);
    let line = first_line(&mut contender);
    contender.wait().unwrap();
    let parts: Vec<&str> = line.split(' ').collect();
    check(
        "second process fails at once and can name the holder",
        parts[0] == "busy" && parts[1] == holder_pid,
        format!(
            "read pid {} (holder is {holder_pid}) after {} microseconds",
            parts[1], parts[2]
        ),
    );

    holder.kill().unwrap();
    holder.wait().unwrap();
    let after_kill = lock::acquire(&path, "parent", Duration::ZERO).unwrap();
    check(
        "after kill -9 of the holder the lock is free",
        matches!(after_kill, Acquire::Held(_)),
        "the file still had the old pid, the lock itself was gone",
    );
    drop(after_kill);

    // A holder that has started another program, then dies.
    let mut holder = spawn_self(&["child-holder", path_str, "with-child"]);
    let line = first_line(&mut holder);
    let sleep_pid = line.split(' ').nth(2).unwrap().to_string();
    holder.kill().unwrap();
    holder.wait().unwrap();
    let child_alive = Command::new("kill")
        .args(["-0", &sleep_pid])
        .status()
        .is_ok_and(|s| s.success());
    let got = lock::acquire(&path, "parent", Duration::ZERO).unwrap();
    check(
        "a command started by the holder does not keep the lock",
        child_alive && matches!(got, Acquire::Held(_)),
        format!("holder killed, its `sleep` (pid {sleep_pid}) still running: {child_alive}"),
    );
    drop(got);
    Command::new("kill").arg(&sleep_pid).status().ok();

    // What a loser reads in the moment between the lock and the write of the pid.
    for (settle, gap) in [
        (Duration::ZERO, Duration::ZERO),
        (Duration::ZERO, Duration::from_micros(300)),
        (Duration::from_millis(20), Duration::from_micros(300)),
    ] {
        let rounds = 400;
        let (mut busy, mut stale) = (0, 0);
        for round in 0..rounds {
            let tag = format!("round-{round}");
            let go = Arc::new(std::sync::Barrier::new(2));
            let holder = std::thread::spawn({
                let (path, tag, go) = (path.clone(), tag.clone(), go.clone());
                move || {
                    go.wait();
                    lock::acquire_with_gap(&path, &tag, settle, gap).unwrap()
                }
            });
            go.wait();
            let mine = lock::acquire_with_gap(&path, &tag, settle, gap).unwrap();
            let theirs = holder.join().unwrap();
            for outcome in [&mine, &theirs] {
                if let Acquire::Busy(text) = outcome {
                    busy += 1;
                    stale += usize::from(*text != tag);
                }
            }
        }
        let label = format!(
            "holder writes its pid {} after the lock, loser reads {}",
            if gap.is_zero() {
                "right".to_string()
            } else {
                ms(gap)
            },
            if settle.is_zero() {
                "at once".to_string()
            } else {
                format!("after {}", ms(settle))
            },
        );
        let detail =
            format!("{stale} of {busy} losers read the pid of an earlier holder or nothing");
        if settle.is_zero() {
            note(format!("{label}: {detail}"));
        } else {
            check(&label, stale == 0 && busy > 0, detail);
        }
    }
}

/// SQLite's own exclusive locking mode as the lock.
fn sqlite_exclusive(dir: &Path) {
    println!("\n8. SQLite's exclusive locking mode in place of the lock file");
    let path = dir.join("exclusive.db");
    let mut writer = spawn_self(&[
        "child-writer",
        path.to_str().unwrap(),
        Mode::WAL_FULL_EXCL.name(),
        "256",
    ]);
    first_line(&mut writer);

    let start = Instant::now();
    let second = store::open(&path, Mode::WAL_FULL);
    let outcome = match second {
        Ok(conn) => match conn.query_row("SELECT COUNT(*) FROM events", [], |r| r.get::<_, i64>(0))
        {
            Ok(n) => format!("opened and read {n} rows"),
            Err(e) => format!("opened, the read failed: {e}"),
        },
        Err(e) => format!("open failed: {e}"),
    };
    note(format!(
        "a second process, read and write: {outcome} ({})",
        ms(start.elapsed())
    ));

    let start = Instant::now();
    let outcome = match store::open_reader(&path)
        .and_then(|c| c.query_row("SELECT COUNT(*) FROM events", [], |r| r.get::<_, i64>(0)))
    {
        Ok(n) => format!("read {n} rows"),
        Err(e) => format!("failed: {e}"),
    };
    note(format!(
        "a second process, read only: {outcome} ({})",
        ms(start.elapsed())
    ));

    writer.kill().unwrap();
    writer.wait().unwrap();
    let after = store::open(&path, Mode::WAL_FULL)
        .and_then(|c| c.query_row("SELECT COUNT(*) FROM events", [], |r| r.get::<_, i64>(0)));
    check(
        "after kill -9 of the holder the database opens",
        after.is_ok(),
        format!("{after:?}"),
    );

    // For comparison: the lock file, with the database in the normal mode.
    let path: PathBuf = dir.join("shared.db");
    let mut writer = spawn_self(&[
        "child-writer",
        path.to_str().unwrap(),
        Mode::WAL_FULL.name(),
        "256",
    ]);
    first_line(&mut writer);
    let read = store::open_reader(&path)
        .and_then(|c| c.query_row("SELECT COUNT(*) FROM events", [], |r| r.get::<_, i64>(0)));
    check(
        "normal mode: another process can read while the writer runs",
        read.is_ok(),
        format!("{read:?}"),
    );
    writer.kill().unwrap();
    writer.wait().unwrap();
}
