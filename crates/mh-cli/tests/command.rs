//! The program `mh` itself, against a model server in this process.

use std::path::Path;
use std::process::{Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::process::Command;

/// Answers each request with the next list of events, and keeps the bodies. When there
/// is no list left, the request gets no answer.
async fn model_server(replies: Vec<Vec<Value>>) -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let seen = bodies.clone();
    tokio::spawn(async move {
        let mut replies = replies.into_iter();
        let mut open = Vec::new();
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut got = Vec::new();
            let body: Value = loop {
                let mut chunk = [0; 4096];
                let n = socket.read(&mut chunk).await.unwrap();
                assert!(n > 0, "the request ended early");
                got.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&got);
                if let Some((_, body)) = text.split_once("\r\n\r\n")
                    && let Ok(body) = serde_json::from_str(body)
                {
                    break body;
                }
            };
            seen.lock().unwrap().push(body);
            match replies.next() {
                Some(events) => {
                    let events: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
                    let head = "HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n";
                    let answer = format!("{head}{events}");
                    socket.write_all(answer.as_bytes()).await.unwrap();
                }
                None => open.push(socket),
            }
        }
    });
    (url, bodies)
}

fn item(index: u32, item: Value) -> Value {
    json!({"type": "response.output_item.done", "output_index": index, "item": item})
}

fn call(id: &str, name: &str, arguments: Value) -> Value {
    json!({"type": "function_call", "call_id": id, "name": name, "arguments": arguments.to_string()})
}

fn message(text: &str) -> Value {
    json!({"type": "message", "content": [{"type": "output_text", "text": text}]})
}

fn done() -> Value {
    json!({"type": "response.completed", "response": {"usage": {"input_tokens": 7, "output_tokens": 2}}})
}

/// A home directory with a profile on top of `desktop`, and a project in it.
fn home(url: &str) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("config/mh");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::create_dir(home.path().join("work")).unwrap();
    std::fs::write(home.path().join("work/a.txt"), "the answer is 42").unwrap();
    let profile = format!(
        r#"[profile]
extends = "desktop"

[plugin.llm-core]
providers = ["local"]
default_model = "local/m"

[plugin.llm-core.provider.local]
base_url = {{ openai-responses = "{url}" }}
api_key_env = "TEST_KEY"
protocol = "openai-responses"
"#
    );
    std::fs::write(config.join("desktop.toml"), profile).unwrap();
    home
}

fn mh(home: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mh"));
    command
        .args(args)
        .current_dir(home.join("work"))
        .env_clear()
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("TEST_KEY", "the-secret-key")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

async fn output(mut command: Command) -> (Output, String, String) {
    let limit = Duration::from_secs(30);
    let output = tokio::time::timeout(limit, command.output()).await;
    let output = output.expect("mh ends").unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let (out, err) = (text(&output.stdout), text(&output.stderr));
    (output, out, err)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_with_several_tools() {
    let (url, bodies) = model_server(vec![
        vec![item(0, call("1", "list_dir", json!({}))), done()],
        vec![
            item(0, call("2", "read_file", json!({"path": "a.txt"}))),
            item(
                1,
                call("3", "write_file", json!({"path": "b", "content": "x"})),
            ),
            done(),
        ],
        vec![
            json!({"type": "response.output_text.delta", "delta": "It is \u{1b}[31m42"}),
            item(0, message("It is \u{1b}[31m42")),
            done(),
        ],
        vec![item(0, message("again")), done()],
    ])
    .await;
    let home = home(&url);
    let (status, out, err) = output(mh(home.path(), &["run", "What is it?"])).await;
    assert!(status.status.success(), "{err}");
    // Without the escape character, so it cannot control the terminal.
    assert_eq!(out, "It is [31m42\n");
    for part in [
        "→ list_dir",
        "✓ a.txt",
        "✓ the answer is 42",
        "✗",
        "21 tokens in",
    ] {
        assert!(err.contains(part), "`{part}` is not in: {err}");
    }
    assert!(!home.path().join("work/b").exists());
    let last = bodies.lock().unwrap().last().unwrap().clone();
    let result = last["input"].as_array().unwrap().last().unwrap().clone();
    assert!(
        result["output"]
            .as_str()
            .unwrap()
            .contains("nobody can approve")
    );

    // The same session goes on.
    let session = err.split_once("session ").unwrap().1;
    let session = session.lines().next().unwrap();
    let more = mh(home.path(), &["run", "--session", session, "And now?"]);
    let (status, out, err) = output(more).await;
    assert!(status.status.success(), "{err}");
    assert_eq!(out, "again\n");
    let inputs = bodies.lock().unwrap().last().unwrap()["input"].clone();
    assert_eq!(inputs.as_array().unwrap().len(), 9);

    // The key is in no file.
    let files = std::process::Command::new("grep")
        .args(["-r", "the-secret-key"])
        .arg(home.path())
        .output()
        .unwrap();
    assert!(files.stdout.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_process_is_refused() {
    let (url, bodies) = model_server(vec![]).await;
    let home = home(&url);
    let mut first = mh(home.path(), &["run", "wait"]).spawn().unwrap();
    until_requests(&bodies, 1).await;

    let pid = first.id().unwrap().to_string();
    let (status, _, err) = output(mh(home.path(), &["run", "me too"])).await;
    assert_eq!(status.status.code(), Some(1));
    assert!(err.contains(&format!("process {pid}")), "{err}");
    assert!(first.try_wait().unwrap().is_none());
    interrupt(&mut first).await;
    assert_eq!(outcomes(home.path()), [stopped()]);
}

async fn until_requests(bodies: &Mutex<Vec<Value>>, n: usize) {
    let wait = async {
        while bodies.lock().unwrap().len() < n {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let limit = Duration::from_secs(30);
    tokio::time::timeout(limit, wait).await.expect("a request");
}

/// Ctrl-C.
async fn interrupt(mh: &mut tokio::process::Child) {
    let pid = mh.id().unwrap().to_string();
    let kill = std::process::Command::new("kill")
        .args(["-INT", &pid])
        .status();
    assert!(kill.unwrap().success());
    let status = tokio::time::timeout(Duration::from_secs(30), mh.wait());
    assert_eq!(status.await.unwrap().unwrap().code(), Some(130));
}

/// How the turns in the log ended, from the oldest to the newest.
fn outcomes(home: &Path) -> Vec<Value> {
    let db = rusqlite::Connection::open(home.join("data/mh/sessions.db")).unwrap();
    let query = "SELECT json FROM events WHERE kind = 'turn_ended' ORDER BY at";
    let mut query = db.prepare(query).unwrap();
    let rows = query.query_map([], |row| row.get::<_, String>(0)).unwrap();
    rows.map(|json| serde_json::from_str::<Value>(&json.unwrap()).unwrap()["outcome"].clone())
        .collect()
}

fn stopped() -> Value {
    json!({"cancelled": {"reason": "mh stopped"}})
}

/// The protocol plugin must not stop before the agent. That depends on the timing, so
/// one run is not enough.
#[tokio::test(flavor = "multi_thread")]
async fn a_signal_cancels_the_turn() {
    const RUNS: usize = 8;
    let (url, bodies) = model_server(vec![]).await;
    let home = home(&url);
    for i in 1..=RUNS {
        let mut mh = mh(home.path(), &["run", "wait"]).spawn().unwrap();
        until_requests(&bodies, i).await;
        interrupt(&mut mh).await;
    }
    assert_eq!(outcomes(home.path()), vec![stopped(); RUNS]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_directories_of_mh_are_out_of_reach() {
    let read = |id, path| {
        item(
            id,
            call(&id.to_string(), "read_file", json!({"path": path})),
        )
    };
    let (url, bodies) = model_server(vec![
        vec![
            read(0, "config/mh/desktop.toml"),
            read(1, "data/mh/sessions.db"),
            read(2, "state/mh/mh.log"),
            read(3, "work/a.txt"),
            done(),
        ],
        vec![item(0, message("ok")), done()],
    ])
    .await;
    let home = home(&url);
    let mut command = mh(home.path(), &["run", "look"]);
    command.current_dir(home.path());
    let (status, _, err) = output(command).await;
    assert!(status.status.success(), "{err}");
    let last = bodies.lock().unwrap().last().unwrap().clone();
    let items = last["input"].as_array().unwrap();
    let results: Vec<_> = items
        .iter()
        .filter_map(|item| item["output"].as_str())
        .collect();
    assert_eq!(results.len(), 4);
    for refused in &results[..3] {
        assert!(refused.contains("directory of mh itself"), "{refused}");
    }
    assert_eq!(results[3], "the answer is 42");
}

#[tokio::test(flavor = "multi_thread")]
async fn mistakes_are_explained() {
    let home = home("http://127.0.0.1:1");
    let profile = home.path().join("config/mh/bad.toml");
    std::fs::write(
        &profile,
        "[profile]\nextends = \"desktop\"\n[plugin.llm-core]\nwrong = 1\n",
    )
    .unwrap();
    let (status, _, err) = output(mh(home.path(), &["run", "--profile", "bad", "x"])).await;
    assert_eq!(status.status.code(), Some(1));
    assert!(err.contains("bad.toml:4:"), "{err}");
    assert!(err.contains("wrong"), "{err}");

    let mut command = mh(home.path(), &["run", "--session", "nope", "x"]);
    command.env_remove("TEST_KEY");
    let (status, _, err) = output(command).await;
    assert_eq!(status.status.code(), Some(1));
    assert!(err.contains("there is no such session"), "{err}");

    let mut command = mh(home.path(), &["run", "x"]);
    command.env_remove("TEST_KEY");
    let (status, _, err) = output(command).await;
    assert_eq!(status.status.code(), Some(1));
    assert!(err.contains("set TEST_KEY"), "{err}");
}
