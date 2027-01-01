//! The program `mh` itself, against a model server in this process.

use std::fs::File;
use std::io::{Read as _, Write as _};
use std::path::Path;
use std::process::{Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustix::fs::{Mode, OFlags};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::process::{Child, Command};

/// Like [`answers`], with the events of a stream for each request.
async fn model_server(replies: Vec<Vec<Value>>) -> (String, Arc<Mutex<Vec<Value>>>) {
    answers(replies.iter().map(|events| sse(events)).collect()).await
}

fn sse(events: &[Value]) -> String {
    let events: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
    format!("HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n{events}")
}

fn refusal(status: &str, code: &str) -> String {
    let body = json!({"error": {"message": "no", "code": code}});
    format!("HTTP/1.1 {status}\r\nconnection: close\r\n\r\n{body}")
}

/// Gives each request the next answer, and keeps the bodies. When there is none left,
/// the request gets no answer.
async fn answers(replies: Vec<String>) -> (String, Arc<Mutex<Vec<Value>>>) {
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
                Some(answer) => socket.write_all(answer.as_bytes()).await.unwrap(),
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
            item(2, call("4", "shell", json!({"command": "echo > c"}))),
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
    // Nobody can answer here.
    assert_eq!(err.matches("stdin is not a terminal").count(), 2, "{err}");
    assert!(!home.path().join("work/b").exists());
    assert!(!home.path().join("work/c").exists());
    let last = bodies.lock().unwrap().last().unwrap().clone();
    // The list of the roles comes after the results, at the end of the request.
    let inputs = last["input"].as_array().unwrap();
    let result = inputs
        .iter()
        .rev()
        .find(|item| item["output"].is_string())
        .unwrap();
    assert!(
        result["output"]
            .as_str()
            .unwrap()
            .contains("did not approve")
    );

    // The same session goes on.
    let session = err.split_once("session ").unwrap().1;
    let session = session.lines().next().unwrap();
    let more = mh(home.path(), &["run", "--session", session, "And now?"]);
    let (status, out, err) = output(more).await;
    assert!(status.status.success(), "{err}");
    assert_eq!(out, "again\n");
    let inputs = bodies.lock().unwrap().last().unwrap()["input"].clone();
    let items = inputs.as_array().unwrap();
    // The messages of the session stay the same; the list of the roles is one more.
    assert!(roles_note(items.last().unwrap()));
    let counted = items.iter().filter(|item| !roles_note(item)).count();
    assert_eq!(counted, 11);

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

/// A terminal: the side of the user, and the side of the program.
fn terminal() -> (File, File) {
    let user = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
    grantpt(&user).unwrap();
    unlockpt(&user).unwrap();
    let name = ptsname(&user, Vec::new()).unwrap();
    let flags = OFlags::RDWR | OFlags::NOCTTY;
    let program = rustix::fs::open(name, flags, Mode::empty()).unwrap();
    (user.into(), program.into())
}

/// Reads stderr until it has `part`.
async fn until(mh: &mut Child, part: &str) -> String {
    let err = mh.stderr.as_mut().unwrap();
    let mut seen = Vec::new();
    let read = async {
        while !String::from_utf8_lossy(&seen).contains(part) {
            let n = err.read_buf(&mut seen).await.unwrap();
            assert!(n > 0, "it ended: {}", String::from_utf8_lossy(&seen));
        }
    };
    let read = tokio::time::timeout(Duration::from_secs(30), read).await;
    let seen = String::from_utf8_lossy(&seen).into_owned();
    assert!(read.is_ok(), "`{part}` is not in: {seen}");
    seen
}

/// The note that `tool-task` adds at the end of a request: the agents that the model
/// can give a task to.
fn roles_note(item: &Value) -> bool {
    item["content"]
        .as_str()
        .is_some_and(|text| text.starts_with("The agents that you can give a task to"))
}

/// What the model got as the results of its calls, in the last request.
fn results(bodies: &Mutex<Vec<Value>>) -> Vec<String> {
    let last = bodies.lock().unwrap().last().unwrap()["input"].clone();
    let items = last.as_array().unwrap().iter();
    items
        .filter_map(|item| item["output"].as_str().map(str::to_string))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_user_approves_at_the_terminal() {
    let shell = |id, command| {
        item(
            id,
            call(&id.to_string(), "shell", json!({"command": command})),
        )
    };
    let (url, bodies) = model_server(vec![
        vec![
            shell(0, "echo one > a; echo out; exit 3"),
            item(
                1,
                call("1", "write_file", json!({"path": "b", "content": "two"})),
            ),
            shell(2, "echo > c"),
            done(),
        ],
        vec![item(0, message("ok")), done()],
    ])
    .await;
    let home = home(&url);
    let (mut user, program) = terminal();
    let mut command = mh(home.path(), &["run", "go"]);
    let mut mh = command.stdin(program).spawn().unwrap();
    // The whole call is shown, and nothing has run yet.
    let shown = until(&mut mh, "[y/N] ").await;
    assert!(shown.contains("echo one > a; echo out; exit 3"), "{shown}");
    assert!(!home.path().join("work/a").exists());
    user.write_all(b"y\n").unwrap();
    until(&mut mh, "[y/N] ").await;
    // The second line comes too early for the next question.
    user.write_all(b"yes\nyes\n").unwrap();
    until(&mut mh, "[y/N] ").await;
    // Only a yes counts.
    user.write_all(b"\n").unwrap();
    let (status, out, err) = finish(mh).await;
    assert!(status.success(), "{err}");
    assert_eq!(out, "ok\n");
    let read = |name: &str| std::fs::read_to_string(home.path().join("work").join(name));
    assert_eq!(read("a").unwrap(), "one\n");
    assert_eq!(read("b").unwrap(), "two");
    assert!(read("c").is_err());
    let results = results(&bodies);
    assert_eq!(results[0], "Error: out\n[exit code 3]");
    assert!(results[2].contains("did not approve"), "{}", results[2]);
}

async fn finish(mh: Child) -> (std::process::ExitStatus, String, String) {
    let limit = Duration::from_secs(30);
    let output = tokio::time::timeout(limit, mh.wait_with_output()).await;
    let output = output.expect("mh ends").unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (output.status, text(&output.stdout), text(&output.stderr))
}

/// Ctrl-C has to work although a thread still reads from the terminal.
#[tokio::test(flavor = "multi_thread")]
async fn a_signal_during_a_question() {
    let write = json!({"path": "b", "content": "x"});
    let ask = vec![item(0, call("1", "write_file", write)), done()];
    let (url, _) = model_server(vec![ask]).await;
    let home = home(&url);
    let (_user, program) = terminal();
    let mut command = mh(home.path(), &["run", "go"]);
    let mut mh = command.stdin(program).spawn().unwrap();
    until(&mut mh, "[y/N] ").await;
    interrupt(&mut mh).await;
    assert_eq!(outcomes(home.path()), [stopped()]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_killed_process_leaves_a_session_that_goes_on() {
    let write = json!({"path": "b", "content": "x"});
    let (url, bodies) = model_server(vec![
        vec![item(0, call("1", "write_file", write)), done()],
        vec![item(0, message("fine")), done()],
        // The third request gets no answer, and the fourth is the last test.
    ])
    .await;
    let home = home(&url);
    let (_user, program) = terminal();
    let mut command = mh(home.path(), &["run", "go"]);
    let mut first = command.stdin(program).spawn().unwrap();
    // While it waits for the user.
    let shown = until(&mut first, "[y/N] ").await;
    let session = shown.split_once("session ").unwrap().1;
    let session = session.lines().next().unwrap();
    first.kill().await.unwrap();

    let more = |prompt| mh(home.path(), &["run", "--session", session, prompt]);
    let (status, out, err) = output(more("And now?")).await;
    assert!(status.status.success(), "{err}");
    assert_eq!(out, "fine\n");
    assert!(!home.path().join("work/b").exists());
    // The call has a result, but it does not say that the user refused.
    let results = results(&bodies);
    assert_eq!(results.len(), 1);
    assert!(!results[0].contains("did not approve"), "{}", results[0]);

    // While the model writes.
    let mut third = more("wait").spawn().unwrap();
    until_requests(&bodies, 3).await;
    third.kill().await.unwrap();
    let mut fourth = more("again").spawn().unwrap();
    until_requests(&bodies, 4).await;
    let last = bodies.lock().unwrap()[3]["input"].clone();
    let last = last
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|item| !roles_note(item))
        .unwrap()["content"]
        .clone();
    assert_eq!(last, "again");
    interrupt(&mut fourth).await;
    let outcomes = outcomes(home.path());
    assert_eq!(outcomes.len(), 4);
    for killed in [0, 2] {
        let reason = outcomes[killed]["failed"]["reason"].as_str();
        assert!(
            reason.is_some_and(|r| r.contains("mh stopped")),
            "{outcomes:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn old_reasoning_does_not_go_to_another_model() {
    let reasoning = json!({"type": "reasoning", "summary": [], "encrypted_content": "opaque"});
    let responses = |text| sse(&[item(0, reasoning.clone()), item(1, message(text)), done()]);
    let chat = json!({"choices": [{"delta": {"content": "hi", "reasoning": "chat-thought"},
        "finish_reason": "stop"}]});
    let chat = sse(&[chat, json!("[DONE]")]);
    let (url, bodies) = answers(vec![
        responses("one"),
        responses("two"),
        chat,
        responses("four"),
    ])
    .await;
    let home = home(&url);
    let file = home.path().join("config/mh/desktop.toml");
    let profile = std::fs::read_to_string(&file).unwrap();
    let profile = profile
        .replace("[\"local\"]", "[\"local\", \"other\"]")
        .replace("\"local/m\"", "\"MODEL\"");
    let other = format!(
        "\n[plugin.llm-core.provider.other]\nbase_url = {{ openai-chat = \"{url}\" }}\n\
         api_key_env = \"TEST_KEY\"\nprotocol = \"openai-chat\"\n"
    );
    let mut session = String::new();
    for model in ["local/m", "local/n", "other/m", "local/m"] {
        std::fs::write(&file, profile.replace("MODEL", model) + &other).unwrap();
        let mut args = vec!["run", "go"];
        if !session.is_empty() {
            args.extend(["--session", &session]);
        }
        let (status, _, err) = output(mh(home.path(), &args)).await;
        assert!(status.status.success(), "{model}: {err}");
        let id = err.split_once("session ").unwrap().1;
        session = id.lines().next().unwrap().to_string();
    }
    let bodies = bodies.lock().unwrap();
    // Another model of the same provider, then another provider with another protocol.
    for body in &bodies[1..3] {
        assert!(!body.to_string().contains("opaque"), "{body}");
    }
    // Back at the first model: its own reasoning, and nothing of the others.
    let last = bodies[3].to_string();
    assert_eq!(last.matches("opaque").count(), 1, "{last}");
    assert!(!last.contains("chat-thought"));
    for text in ["one", "two", "hi"] {
        assert!(last.contains(&format!("\"{text}\"")), "{last}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retry_does_not_repeat_the_text() {
    let delta = |text| json!({"type": "response.output_text.delta", "delta": text});
    let run = async |first: &'static str, on_terminal: bool| {
        let (url, bodies) = model_server(vec![
            // The connection ends too early.
            vec![delta(first)],
            vec![
                delta("Hello "),
                delta("world"),
                item(0, message("Hello world")),
                done(),
            ],
        ])
        .await;
        let home = home(&url);
        let mut command = mh(home.path(), &["run", "go"]);
        if !on_terminal {
            let (status, out, err) = output(command).await;
            assert!(status.status.success(), "{err}");
            return out;
        }
        let (mut user, program) = terminal();
        let mh = command.stdout(program).spawn().unwrap();
        drop(command);
        let screen = tokio::task::spawn_blocking(move || {
            let mut screen = Vec::new();
            let mut part = [0; 1024];
            // Linux gives an error at the end.
            while let Ok(n) = user.read(&mut part)
                && n > 0
            {
                screen.extend_from_slice(&part[..n]);
            }
            String::from_utf8(screen).unwrap()
        });
        let (status, _, err) = finish(mh).await;
        assert!(status.success(), "{err}");
        assert_eq!(bodies.lock().unwrap().len(), 2);
        screen.await.unwrap().replace('\r', "")
    };
    let (same, different, file) = tokio::join!(
        run("Hello wor", true),
        run("Good", true),
        run("Good", false)
    );
    assert_eq!(same, "Hello world\n");
    // This cannot be taken back, so the reply starts on a new line.
    assert_eq!(different, "Good\nHello world\n");
    assert_eq!(file, "Hello world\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_chatgpt_plan() {
    let (url, bodies) = answers(vec![
        sse(&[item(0, message("hi")), done()]),
        refusal(
            "429 Too Many Requests",
            "subscription_sharing_usage_limit_exceeded",
        ),
        refusal("401 Unauthorized", "token_revoked"),
    ])
    .await;
    let home = home("http://127.0.0.1:1");
    let profile = format!(
        "[profile]\nextends = \"desktop\"\n[plugin.llm-core]\nproviders = [\"openai\"]\n\
         default_model = \"openai/m\"\n[plugin.llm-core.auth]\nopenai = \"siwc\"\n\
         [plugin.llm-core.provider.openai]\nbase_url = {{ openai-responses = \"{url}\" }}\n"
    );
    std::fs::write(home.path().join("config/mh/desktop.toml"), profile).unwrap();
    let run = || output(mh(home.path(), &["run", "x"]));

    let (status, _, err) = run().await;
    assert_eq!(status.status.code(), Some(1));
    assert!(err.contains("run `mh auth login openai`"), "{err}");

    // The file as `mh auth import` takes it.
    let (status, id, err) = output(mh(home.path(), &["auth", "host-id"])).await;
    assert!(status.status.success(), "{err}");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let now = now.unwrap().as_secs();
    let record = json!({
        "provider": "openai", "host_id": id.trim(), "client_id": "c", "subject": "s",
        "email": "a@b", "signed_in_at": now,
        "tokens": {"access": "the-token", "refresh": "r", "id": "i",
            "expires_at": now + 3000, "scopes": []},
    });
    let file = home.path().join("work/credentials.json");
    std::fs::write(&file, record.to_string()).unwrap();
    let (status, _, err) = output(mh(home.path(), &["auth", "import", "credentials.json"])).await;
    assert!(status.status.success(), "{err}");
    assert!(err.contains("Signed in as a@b"), "{err}");

    let (status, out, err) = run().await;
    assert!(status.status.success(), "{err}");
    assert_eq!(out, "hi\n");
    let first = bodies.lock().unwrap()[0].clone();
    assert_eq!(first["tools"], Value::Null);
    assert_eq!(first["input"][0]["type"], "additional_tools");

    // The plan is used up. There is no second request.
    let (status, _, err) = run().await;
    assert_eq!(status.status.code(), Some(1));
    assert!(
        err.contains("See Usage in the settings of ChatGPT"),
        "{err}"
    );
    assert_eq!(bodies.lock().unwrap().len(), 2);
    let last = outcomes(home.path()).pop().unwrap();
    assert!(last["failed"].is_object(), "{last}");

    // The provider ended the session. After this, there is no request at all.
    for _ in 0..2 {
        let (status, _, err) = run().await;
        assert_eq!(status.status.code(), Some(1));
        assert!(err.contains("run `mh auth login openai`"), "{err}");
        assert_eq!(bodies.lock().unwrap().len(), 3);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_and_its_text_client() {
    let read = json!({"path": "a.txt"});
    let (url, bodies) = model_server(vec![
        vec![item(0, call("1", "read_file", read)), done()],
        vec![item(0, message("It is 42")), done()],
    ])
    .await;
    let home = home(&url);
    let config = home.path().join("config/mh");
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = port.local_addr().unwrap();
    drop(port);
    let desktop = std::fs::read_to_string(config.join("desktop.toml")).unwrap();
    let server = desktop.replace("\"desktop\"", "\"server\"");
    let server = format!("{server}\n[plugin.rpc-server]\nbind = \"{addr}\"\n");
    std::fs::write(config.join("server.toml"), server).unwrap();
    let remote =
        format!("[profile]\nextends = \"remote\"\n[plugin.rpc-client]\nurl = \"ws://{addr}\"\n");
    std::fs::write(config.join("remote.toml"), remote).unwrap();

    // Without a server, and first even without a token.
    let run = || {
        let mut command = mh(home.path(), &["run", "--profile", "remote", "look"]);
        // The server reads the file in its own working directory.
        command.current_dir(home.path());
        command
    };
    let (status, _, err) = output(run()).await;
    assert_eq!(status.status.code(), Some(1));
    assert!(err.contains("cannot read the token file"), "{err}");
    std::fs::write(config.join("token"), "a-token").unwrap();
    let (status, _, err) = output(run()).await;
    assert_eq!(status.status.code(), Some(1));
    assert!(
        err.contains(&format!("cannot connect to ws://{addr}")),
        "{err}"
    );
    std::fs::remove_file(config.join("token")).unwrap();

    let mut server = mh(home.path(), &["--profile", "server"]).spawn().unwrap();
    let up = async {
        while tokio::net::TcpStream::connect(addr).await.is_err() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let limit = Duration::from_secs(30);
    tokio::time::timeout(limit, up).await.expect("the server");
    let there = |cwd: &str| {
        let args = ["run", "--profile", "remote", "--cwd", cwd, "look"];
        mh(home.path(), &args)
    };
    // The client is in this directory, but the server is not.
    let (status, _, err) = output(there("work")).await;
    assert_eq!(status.status.code(), Some(1));
    assert!(err.contains("work: the path is not absolute"), "{err}");
    let (status, out, err) = output(there("~/work")).await;
    assert!(status.status.success(), "{err}");
    assert_eq!(out, "It is 42\n");
    assert!(err.contains("the answer is 42"), "{err}");

    // An interrupt of the client cancels its turn, and the server goes on.
    let mut client = run().spawn().unwrap();
    until_requests(&bodies, 3).await;
    // The client can only cancel a turn that it knows.
    tokio::time::sleep(Duration::from_millis(300)).await;
    interrupt(&mut client).await;
    let is_cancelled = async {
        while outcomes(home.path()).len() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(limit, is_cancelled)
        .await
        .expect("the end of the turn");
    assert!(outcomes(home.path())[1]["cancelled"].is_object());
    assert!(server.try_wait().unwrap().is_none());

    let pid = server.id().unwrap().to_string();
    let kill = std::process::Command::new("kill")
        .args(["-TERM", &pid])
        .status();
    assert!(kill.unwrap().success());
    let status = tokio::time::timeout(limit, server.wait()).await.unwrap();
    assert!(status.unwrap().success());

    // The sign-in must not start when there is nobody who could take the credentials.
    let (status, _, err) = output(mh(home.path(), &["auth", "push"])).await;
    assert_eq!(status.status.code(), Some(1));
    assert!(
        err.contains("cannot connect") && !err.contains("browser"),
        "{err}"
    );
    let push = ["auth", "push", "--profile", "desktop"];
    let (status, _, err) = output(mh(home.path(), &push)).await;
    assert_eq!(status.status.code(), Some(1));
    assert!(err.contains("has no plugin `rpc-client`"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_directory_for_a_new_session() {
    let read = |id| item(0, call(id, "read_file", json!({"path": "a.txt"})));
    let (url, _) = model_server(vec![
        vec![read("1"), done()],
        vec![item(0, message("one")), done()],
        vec![read("2"), done()],
        vec![item(0, message("two")), done()],
    ])
    .await;
    let home = home(&url);
    for cwd in ["../work", "~/work"] {
        let mut command = mh(home.path(), &["run", "--cwd", cwd, "look"]);
        std::fs::create_dir_all(home.path().join("other")).unwrap();
        command.current_dir(home.path().join("other"));
        let (status, _, err) = output(command).await;
        assert!(status.status.success(), "{err}");
        assert!(err.contains("the answer is 42"), "{err}");
    }
}

/// Runs the one service of the test like launchd and systemd do: with the program,
/// the directory and the environment from its file. Both names of the program are here.
const SERVICE_MANAGER: &str = r#"#!/usr/bin/env bash
cd "$(dirname "$0")"
echo "$*" >> calls
begin() {
  if [[ $(basename "$0") == launchctl ]]; then
    get() { plutil -extract "$1" raw -o - file; }
    directory=$(get WorkingDirectory) log=$(get StandardErrorPath) command=()
    for ((i = 0; i < $(get ProgramArguments); i++)); do command+=("$(get ProgramArguments.$i)"); done
  else
    get() { sed -n "s/^$1=//p" file; }
    directory=$(get WorkingDirectory) log=$(get StandardError)
    log=${log#append:}
    eval "command=($(get ExecStart))"
  fi
  (cd "$directory" && exec "${command[@]}" < /dev/null > /dev/null 2>> "$log") &
  echo $! > pid
}
end() {
  if [[ -f pid ]]; then
    kill "$(cat pid)" 2> /dev/null
    while kill -0 "$(cat pid)" 2> /dev/null; do sleep 0.02; done
    rm pid
  fi
}
alive() { [[ -f pid ]] && kill -0 "$(cat pid)" 2> /dev/null; }
case "$*" in
  bootstrap*) cp "${@: -1}" file; begin ;;
  bootout*) end; rm file ;;
  print*) [[ -f file ]] || exit 113; ! alive || echo "	pid = $(cat pid)" ;;
  *" enable "*) cp "${@: -1}" file ;;
  *" restart "*) end; begin ;;
  *" disable "*) end; rm -f file ;;
  *" show "*) if alive; then cat pid; else echo 0; fi ;;
  show-user*) echo no ;;
esac
"#;

#[tokio::test(flavor = "multi_thread")]
async fn a_daemon() {
    use std::os::unix::fs::PermissionsExt as _;
    let home = home("http://127.0.0.1:1");
    let config = home.path().join("config/mh");
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = port.local_addr().unwrap();
    let server =
        format!("[profile]\nextends = \"server\"\n[plugin.rpc-server]\nbind = \"{addr}\"\n");
    std::fs::write(config.join("server.toml"), server).unwrap();
    let bin = home.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    for name in ["launchctl", "systemctl", "loginctl"] {
        std::fs::write(bin.join(name), SERVICE_MANAGER).unwrap();
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(bin.join(name), mode).unwrap();
    }
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let daemon = async |args: &[&str]| {
        let mut command = mh(home.path(), &[&["daemon"], args].concat());
        command.env("PATH", &path);
        let (status, out, err) = output(command).await;
        (status.status.success(), format!("{out}{err}"))
    };
    let (ok, said) = daemon(&["status"]).await;
    assert!(!ok && said.contains("There is no daemon"), "{said}");
    let (ok, said) = daemon(&["start", "--profile", "desktop"]).await;
    assert!(
        !ok && said.contains("has a window") || cfg!(not(feature = "gui")),
        "{said}"
    );
    let (ok, said) = daemon(&["start"]).await;
    assert!(
        !ok && said.contains("another program already listens"),
        "{said}"
    );
    drop(port);

    // A program that does not start leaves nothing, and says why.
    let data = home.path().join("data/mh");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir(data.join("sessions.lock")).unwrap();
    let (ok, said) = daemon(&["start"]).await;
    assert!(!ok && said.contains("cannot open the lock file"), "{said}");
    let (_, said) = daemon(&["status"]).await;
    assert!(said.contains("There is no daemon"), "{said}");
    std::fs::remove_dir(data.join("sessions.lock")).unwrap();

    let (ok, said) = daemon(&["start"]).await;
    assert!(ok && said.contains(&format!("listens on {addr}")), "{said}");
    assert!(tokio::net::TcpStream::connect(addr).await.is_ok());
    let (ok, said) = daemon(&["start"]).await;
    assert!(!ok && said.contains("already runs"), "{said}");
    let mut desktop = mh(home.path(), &["run", "x"]);
    desktop.env("PATH", &path);
    let (_, _, err) = output(desktop).await;
    assert!(err.contains("That is the daemon"), "{err}");
    // It has no directory of its own.
    let remote =
        format!("[profile]\nextends = \"remote\"\n[plugin.rpc-client]\nurl = \"ws://{addr}\"\n");
    std::fs::write(config.join("remote.toml"), remote).unwrap();
    let (_, _, err) = output(mh(home.path(), &["run", "--profile", "remote", "x"])).await;
    assert!(err.contains("name one with `--cwd`"), "{err}");
    let args = ["run", "--profile", "remote", "--cwd", "~/work", "x"];
    let (_, _, err) = output(mh(home.path(), &args)).await;
    assert!(err.contains("there is no model"), "{err}");
    let (_, before) = daemon(&["status"]).await;
    let (ok, said) = daemon(&["restart"]).await;
    assert!(ok, "{said}");
    let (ok, after) = daemon(&["status"]).await;
    assert!(ok && before != after, "{before}{after}");
    let (ok, said) = daemon(&["stop"]).await;
    assert!(ok, "{said}");
    assert!(tokio::net::TcpStream::connect(addr).await.is_err());
    let (ok, _) = daemon(&["status"]).await;
    assert!(!ok);
}

/// macOS always has a display server. gpui by itself panics without one, or opens a
/// window that nobody can see.
#[cfg(all(target_os = "linux", feature = "gui"))]
#[tokio::test]
async fn a_window_needs_a_display_server() {
    let environments: [&[(&str, &str)]; 4] = [
        &[],
        &[("DISPLAY", ":4242")],
        &[("WAYLAND_DISPLAY", "nobody-is-here")],
        &[("DISPLAY", ":4242"), ("WAYLAND_DISPLAY", "nobody-is-here")],
    ];
    for environment in environments {
        let dir = tempfile::tempdir().unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_mh"));
        command
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .env("HOME", dir.path())
            .env("XDG_RUNTIME_DIR", dir.path())
            .env("XDG_CONFIG_HOME", dir.path().join("config"))
            .env("XDG_DATA_HOME", dir.path().join("data"))
            .env("XDG_STATE_HOME", dir.path().join("state"))
            .env("XDG_CACHE_HOME", dir.path().join("cache"))
            .envs(environment.iter().copied())
            .current_dir(dir.path())
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let output = tokio::time::timeout(Duration::from_secs(20), command.output());
        let output = output.await.expect("mh did not end").unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        println!("{environment:?}: {error}");
        assert_eq!(output.status.code(), Some(1), "{environment:?}: {error}");
        assert!(error.contains("`ui-shell`"), "{environment:?}: {error}");
        assert!(
            error.contains("cannot open a window"),
            "{environment:?}: {error}"
        );
        assert!(!error.contains("panicked"), "{environment:?}: {error}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_config_directory_supplies_a_dotenv_file() {
    let (url, bodies) = model_server(vec![vec![item(0, message("Ready")), done()]]).await;
    let home = home(&url);
    let search = || {
        let mut command = mh(home.path(), &["run", "Search"]);
        command.env_remove("TEST_KEY");
        output(command)
    };
    std::fs::write(home.path().join("work/.env"), "TEST_KEY=project-key\n").unwrap();
    let (status, _, err) = search().await;
    assert!(!status.status.success());
    assert!(err.contains("set TEST_KEY"), "{err}");

    std::fs::write(
        home.path().join("config/mh/.env"),
        "TEST_KEY='model-key'\nBRAVE_SEARCH_API_KEY=search-key\n",
    )
    .unwrap();
    let (status, _, err) = search().await;
    assert!(status.status.success(), "{err}");
    let requests = bodies.lock().unwrap();
    let body = &requests[0];
    let tools = body["tools"].as_array().unwrap();
    assert!(tools.iter().any(|tool| tool["name"] == "web_search"));
    assert!(!body.to_string().contains("model-key"));
    assert!(!body.to_string().contains("search-key"));
}

#[tokio::test(flavor = "multi_thread")]
async fn web_search_is_off_local_or_hosted_for_the_same_profile() {
    let mut cited = message("Found.");
    cited["content"][0]["annotations"] = json!([{
        "type": "url_citation", "url": "https://example.org/page", "title": "Source"
    }]);
    let (url, bodies) = model_server(vec![
        vec![item(0, message("Off")), done()],
        vec![item(0, message("Local")), done()],
        vec![
            item(0, json!({"type":"web_search_call","status":"completed"})),
            item(1, cited),
            done(),
        ],
    ])
    .await;
    let home = home(&url);
    for (key, native) in [(false, false), (true, false), (true, true)] {
        let mut command = mh(home.path(), &["run", "Search"]);
        if key {
            command.env("BRAVE_SEARCH_API_KEY", "private-token");
        }
        if native {
            let path = home.path().join("config/mh/desktop.toml");
            let profile = std::fs::read_to_string(&path).unwrap();
            std::fs::write(path, profile + "native_web_search = true\n").unwrap();
        }
        let (status, out, err) = output(command).await;
        assert!(status.status.success(), "{err}");
        if native {
            assert_eq!(out, "Found. [Source](https://example.org/page)\n");
        }
        let requests = bodies.lock().unwrap();
        let body = requests.last().unwrap();
        assert!(!body.to_string().contains("private-token"));
        let tools = body["tools"].as_array().unwrap();
        let count =
            |field: &str, name: &str| tools.iter().filter(|tool| tool[field] == name).count();
        assert_eq!(count("name", "web_fetch"), 1);
        assert_eq!(count("name", "web_search"), usize::from(key && !native));
        assert_eq!(count("type", "web_search"), usize::from(native));
    }
}
