//! Plugins in JavaScript and TypeScript.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{App, FakeLlm, Step, app, call, check_log, find, plugin, soon, text};
use contract_agent::{Answer, SessionEvent, SessionItem, TurnOutcome};
use contract_llm::Message;
use contract_session::{AgentId, SessionId, ToolCallId, TurnId};
use contract_tools::{
    CallError, ProgressSink, ToolBefore, ToolCall, ToolCx, ToolFilter, ToolOutput,
};
use contract_ui::{Action, Component, DataContribution, UiError, UiFeed};
use futures_util::StreamExt as _;
use mh_cli::{Host, Table, build};
use mh_core::{CancellationToken, Intercept, Manifest, Plugin, RejectCause, Runtime};
use mh_profile::{Paths, Profiles};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

/// Short limits, so that the tests are quick.
const SETTINGS: &str = "memory_limit_mb = 32\ncpu_timeout_ms = 300\nawait_timeout_ms = 600";

/// `js-host` with its settings, and the plugins that the tests need next to it.
fn js(dir: &Path) -> Vec<Arc<dyn Plugin>> {
    js_with(dir, "")
}

fn js_with(dir: &Path, policy: &str) -> Vec<Arc<dyn Plugin>> {
    let paths = Paths::under(&dir.join("mh"));
    std::fs::create_dir_all(&paths.config).unwrap();
    let names = r#"["js-host", "contrib-core", "tool-shell", "approval-default"]"#;
    let profile = format!("[profile]\nplugins = {names}\n[plugin.js-host]\n{SETTINGS}\n{policy}\n");
    std::fs::write(paths.config.join("js.toml"), profile).unwrap();
    let profiles = Profiles {
        builtin: &[],
        dir: paths.config.clone(),
    };
    let host = Host::new(paths, PathBuf::from("/"), Runtime::new());
    let profile = profiles.read("js").unwrap();
    build(&Table::built_in(), &profile, &host, |_| true).unwrap()
}

/// Writes a file of a plugin.
fn write(dir: &Path, file: &str, text: &str) {
    let path = dir.join("mh/config/plugins").join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A plugin `name` that can use all three registries. `body` is the body of `apply`.
fn source(name: &str, body: &str) -> String {
    requesting(name, body, json!({}))
}

fn requesting(name: &str, body: &str, permissions: Value) -> String {
    format!(
        r#"
        import {{ reject, approve, type Context }} from "mh";
        export const manifest = {{
          name: "{name}",
          api: 1,
          permissions: {permissions},
          requires: ["tools.registry", "agent.registry", "ui.registry"],
        }};
        export default async function apply(ctx: Context) {{
          const tools = ctx.require("tools.registry");
          const tool = (name: string, run: Function, sideEffect = false) => tools.register({{
            name, run, sideEffect, description: "", parameters: {{ type: "object" }},
          }});
          {body}
        }}
        void [reject, approve];
        "#
    )
}

fn cx(dir: &Path) -> ToolCx {
    ToolCx {
        session: SessionId::new("s"),
        agent: AgentId::new("default"),
        turn: TurnId::new("t"),
        cwd: dir.join("work"),
        allowed: ToolFilter::All,
        cancel: CancellationToken::new(),
        progress: ProgressSink::new(|_| {}),
        parent: None,
        policy: contract_tools::Policy::default(),
    }
}

impl App {
    async fn call(&self, name: &str, arguments: Value) -> Result<ToolOutput, CallError> {
        let call = ToolCall {
            id: ToolCallId::new("c"),
            name: name.into(),
            arguments,
        };
        let tools = &self.services.tools;
        soon(tools.call(call, cx(Path::new("/")))).await
    }

    fn has_tool(&self, name: &str) -> bool {
        let tools = self.services.tools.list(&ToolFilter::All);
        tools.iter().any(|tool| tool.name == name)
    }

    /// Waits until the tool gives this answer.
    async fn answers(&self, name: &str, answer: &str) {
        soon(async {
            loop {
                match self.call(name, json!({})).await {
                    Ok(output) if output.content == answer => return,
                    _ => tokio::time::sleep(Duration::from_millis(20)).await,
                }
            }
        })
        .await;
    }
}

fn ok(text: &str) -> Result<ToolOutput, CallError> {
    Ok(ToolOutput::ok(text))
}

fn error(result: Result<ToolOutput, CallError>) -> String {
    let output = result.unwrap();
    assert!(output.is_error, "{output:?}");
    output.content
}

/// The example of `plans/plugins.md`.
const WORD_COUNT: &str = include_str!("../../../js/examples/word-count/index.ts");

#[tokio::test(flavor = "multi_thread")]
async fn a_tool_and_a_handler_in_a_turn() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "word-count/index.ts", WORD_COUNT);
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![
            call("1", "word_count", json!({ "text": "one two  three" })),
            call("2", "word_count", json!({ "text": "x".repeat(100_001) })),
        ]),
        Step::Reply(vec![text("done")]),
    ]);
    let a = app(
        dir.path(),
        llm,
        js_with(
            dir.path(),
            "[plugin.js-host.grants.word-count]\nevents=['tool.before']",
        ),
    )
    .await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "count").await;
    assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);
    let log = a.log(&session).await;
    check_log(&log);
    let results: Vec<_> = log
        .iter()
        .filter_map(|event| match event {
            SessionEvent::ToolResult { output, .. } => Some(output.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(results[0], ToolOutput::ok("3"));
    assert!(results[1].is_error);
    let reason = &results[1].content;
    assert!(
        reason.contains("rejected by `js-host/word-count`: the text is too long"),
        "{reason}"
    );
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_plugin_is_loaded_again() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let version = |text: &str| source("p", &format!("tool('v', () => '{text}')"));
    write(dir, "p/index.ts", &version("one"));
    let a = app(dir, FakeLlm::default(), js(dir)).await;
    assert_eq!(a.call("v", json!({})).await, ok("one"));

    write(dir, "p/index.ts", &version("two"));
    a.answers("v", "two").await;

    // Versions that do not work: broken syntax, a broken import, and a failing `apply`
    // after it has registered something.
    write(dir, "p/index.ts", "export const = 1");
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert_eq!(a.call("v", json!({})).await, ok("two"));
    write(dir, "p/index.ts", "import './missing'");
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert_eq!(a.call("v", json!({})).await, ok("two"));
    let body = "tool('v', () => 'three'); tool('w', () => ''); throw new Error('no')";
    write(dir, "p/index.ts", &source("p", body));
    tokio::time::sleep(Duration::from_millis(900)).await;
    a.answers("v", "two").await;
    assert!(!a.has_tool("w"));

    // Also a change of a file that is only imported.
    write(dir, "p/lib/text.js", "export default 'four'");
    let import = "import text from './lib/text';";
    let four = source("p", "tool('v', () => text)");
    write(dir, "p/index.ts", &format!("{import}{four}"));
    a.answers("v", "four").await;
    write(dir, "p/lib/text.js", "export default 'five'");
    a.answers("v", "five").await;

    // A plugin that is only linked, because its author works on it elsewhere.
    let home = dir.join("elsewhere");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("index.ts"), source("l", "tool('l', () => 'one')")).unwrap();
    std::os::unix::fs::symlink(&home, dir.join("mh/config/plugins/l")).unwrap();
    a.answers("l", "one").await;
    std::fs::write(home.join("index.ts"), source("l", "tool('l', () => 'two')")).unwrap();
    a.answers("l", "two").await;

    // A new plugin, and one that goes away.
    write(
        dir,
        "q/index.js",
        &source("q", "tool('q', () => 'q')")
            .replace(", type Context", "")
            .replace(": Context", "")
            .replace(": string", "")
            .replace(": Function", ""),
    );
    a.answers("q", "q").await;
    std::fs::remove_dir_all(dir.join("mh/config/plugins/p")).unwrap();
    soon(async {
        while a.has_tool("v") {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert_eq!(a.call("q", json!({})).await, ok("q"));
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_that_breaks_a_limit_is_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let bad = "tool('loop', () => { for (;;) {} });\n\
               tool('memory', () => { const a = []; for (;;) a.push(new Array(1000).fill(a.length)) });\n\
               tool('fine', () => 'fine');";
    write(dir, "bad/index.ts", &source("bad", bad));
    write(
        dir,
        "good/index.ts",
        &source("good", "tool('good', () => 'good')"),
    );
    let a = app(dir, FakeLlm::default(), js(dir)).await;
    for (round, name, reason) in [(1, "loop", "without a pause"), (2, "memory", "32 MB")] {
        a.answers("fine", "fine").await;
        // Either the error comes from the call, or the plugin was already unloaded.
        match a.call(name, json!({})).await {
            Ok(output) => assert!(output.content.contains(reason), "{output:?}"),
            Err(error) => assert_eq!(error, CallError::Gone(name.into())),
        }
        soon(async {
            while a.has_tool("fine") {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert_eq!(a.call("good", json!({})).await, ok("good"));
        // It comes back only when its files change.
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!a.has_tool("fine"));
        write(
            dir,
            "bad/index.ts",
            &source("bad", &format!("{bad} // {round}")),
        );
    }
    a.answers("fine", "fine").await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_promise_that_never_settles_fails_only_its_call() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    write(
        dir,
        "a/index.ts",
        &source(
            "a",
            "tool('never-there', () => ''); await new Promise(() => {})",
        ),
    );
    let body = "tool('never', () => new Promise(() => {}));\n\
                tool('fine', () => 'fine');\n\
                ctx.on('tool.before', (e) => e.call.name === 'list_dir' ? new Promise(() => {}) : e);";
    write(
        dir,
        "b/index.ts",
        &requesting("b", body, json!({"events":["tool.before"]})),
    );
    let start = Instant::now();
    let a = app(
        dir,
        FakeLlm::default(),
        js_with(dir, "[plugin.js-host.grants.b]\nevents=['tool.before']"),
    )
    .await;
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(!a.has_tool("never-there"));
    assert_eq!(
        error(a.call("never", json!({})).await),
        "there was no result after 600ms"
    );
    match a.call("list_dir", json!({ "path": null })).await {
        Err(CallError::Rejected(rejected)) => {
            assert_eq!(rejected.by, "js-host/b");
            assert_eq!(rejected.cause, RejectCause::Timeout);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(a.call("fine", json!({})).await, ok("fine"));
    a.stop().await;
}

/// The engine is not asked inside of a built-in function, so its thread lives on.
#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_that_is_stuck_can_be_loaded_again() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let stuck = "const big = Array.from({ length: 3e5 }, (_, i) => i);\n\
                 tool('stuck', () => { for (;;) JSON.stringify(big) });";
    write(dir, "p/index.ts", &source("p", stuck));
    let a = app(dir, FakeLlm::default(), js(dir)).await;
    let start = Instant::now();
    let result = a.call("stuck", json!({})).await;
    let waited = start.elapsed();
    match result {
        Ok(output) => assert!(output.is_error, "{output:?}"),
        Err(error) => assert_eq!(error, CallError::Gone("stuck".into())),
    }
    // The limit, 300 ms of grace, and time for a busy machine.
    assert!(waited < Duration::from_millis(1600), "{waited:?}");
    write(
        dir,
        "p/index.ts",
        &source("p", "tool('stuck', () => 'free')"),
    );
    a.answers("stuck", "free").await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unloading_a_plugin_cancels_its_tool() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let body =
        "tool('slow', (_, cx) => cx.call('shell', { command: 'touch started; sleep 60' }), true)";
    write(
        dir,
        "p/index.ts",
        &requesting("p", body, json!({"tools":["shell"]})),
    );
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![call("1", "slow", json!({}))]),
        Step::Reply(vec![text("done")]),
    ]);
    // Without questions.
    let yes = plugin(Manifest::new("yes"), |ctx| async move {
        let approve = |mut event: ToolBefore| async move {
            event.approve("yes");
            Ok(Intercept::Continue(event))
        };
        ctx.on::<ToolBefore>(approve)?;
        Ok(())
    });
    let mut plugins = js_with(dir, "[plugin.js-host.grants.p]\ntools=['shell']");
    plugins.push(yes);
    let a = app(dir, llm, plugins).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "go").await;
    soon(async {
        while !dir.join("work/started").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    std::fs::remove_dir_all(dir.join("mh/config/plugins/p")).unwrap();
    assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);
    let log = a.log(&session).await;
    check_log(&log);
    assert!(log.iter().any(
        |event| matches!(event, SessionEvent::ToolResult { output, .. }
        if output.is_error && output.content.contains("stopped working"))
    ));
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tool_of_a_tool_needs_an_approval() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let body = "tool('outer', async ({ command }, cx) => {\n\
                  try { return 'got ' + await cx.call('shell', { command }) }\n\
                  catch (error) { return 'failed: ' + error.message }\n\
                })";
    write(
        dir,
        "p/index.ts",
        &requesting("p", body, json!({"tools":["shell"]})),
    );
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![
            call("1", "outer", json!({ "command": "echo hi" })),
            call("2", "outer", json!({ "command": "echo no" })),
        ]),
        Step::Reply(vec![text("done")]),
    ]);
    let a = app(
        dir,
        llm,
        js_with(dir, "[plugin.js-host.grants.p]\ntools=['shell']"),
    )
    .await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "go").await;
    let mut events = a.agent.subscribe(session.clone(), None).await.unwrap();
    for (command, answer) in [
        ("echo hi", Answer::approve()),
        ("echo no", Answer::reject()),
    ] {
        let approval = find(&mut events, |item| match item {
            SessionItem::Durable {
                event: SessionEvent::ApprovalRequested { approval, call, .. },
                ..
            } if call.arguments["command"] == command => Some(approval),
            _ => None,
        })
        .await;
        // Longer than the limit for a promise: this time does not count.
        tokio::time::sleep(Duration::from_millis(900)).await;
        a.agent
            .respond(session.clone(), approval, answer)
            .await
            .unwrap();
    }
    assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);
    let Message::ToolResult { content, .. } = &a.llm.last_request().messages[2] else {
        panic!()
    };
    assert!(
        content.starts_with("got ") && content.contains("hi"),
        "{content}"
    );
    let Message::ToolResult { content, .. } = &a.llm.last_request().messages[3] else {
        panic!()
    };
    assert!(
        content.starts_with("failed: ") && content.contains("reject"),
        "{content}"
    );
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn handlers_change_events() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let body = "
        ctx.on('tool.before', (event) => {
          if (event.call.args.see) { console.log(event); return event; }
          if (event.call.args.path === 'secret') return reject('no');
          if (['write_file', 'number'].includes(event.call.name)) return approve(event);
          if (event.call.name === 'read_file') event.call.args.path = 'b.txt';
          if (event.call.name === 'list_dir') return;
          return event;
        });
        ctx.on('tool.before', (event) => event, { priority: 10 });
        const seen = [];
        ctx.on('tool.after', (event) => { seen.push(`${event.call.name}:${event.output.content}`) });
        tool('seen', () => seen);
        tool('number', ({ n }) => typeof n, true);
        ctx.on('context.build', (event) => {
          event.messages.push({ role: 'user', text: 'from js' });
          return event;
        });
        ctx.require('agent.registry').register({
          id: 'js', description: 'd', systemPrompt: 'You are JS.', tools: ['read_file'],
        });";
    write(
        dir,
        "p/index.ts",
        &requesting(
            "p",
            body,
            json!({"events":["tool.before","tool.after","context.build"], "rewrite":true, "agents":true, "approve":true}),
        ),
    );
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![
            call(
                "1",
                "write_file",
                json!({ "path": "b.txt", "content": "text" }),
            ),
            call("2", "read_file", json!({ "path": "a.txt" })),
            call("3", "read_file", json!({ "path": "secret" })),
        ]),
        Step::Reply(vec![text("done")]),
    ]);
    let a = app(dir, llm, js_with(dir, "[plugin.js-host.grants.p]\nevents=['tool.before','tool.after','context.build']\napprove=true\nagents=true\nrewrite=true")).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "go").await;
    let outcome = a.ended(&session, &turn).await;
    assert_eq!(
        outcome,
        TurnOutcome::Completed,
        "{:?}",
        a.log(&session).await
    );

    let messages = a.llm.last_request().messages;
    let last = messages.last().unwrap();
    assert_eq!(*last, Message::user("from js"));
    let results: Vec<_> = messages
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(results[1], "text");
    assert!(results[2].contains("no"), "{results:?}");
    // The log and the request of the first call are the same as before the handler.
    assert_eq!(messages[1], a.llm.requests.lock().unwrap()[1].messages[1]);

    match a.call("list_dir", json!({ "path": null })).await {
        Err(CallError::Rejected(rejected)) => match rejected.cause {
            RejectCause::Error(error) => {
                assert!(error.contains("must return the event"), "{error}")
            }
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
    // The second handler gives it back unchanged. In JavaScript 1.0 becomes 1, and that would
    // be another call than the one that was approved.
    assert_eq!(a.call("number", json!({ "n": 1.0 })).await, ok("number"));
    let seen = a.call("seen", json!({})).await.unwrap().content;
    assert!(seen.contains("read_file:text"), "{seen}");
    let agents = a.agent.list_agents().await.unwrap();
    assert!(agents.iter().any(|agent| agent.id.as_str() == "js"));
    a.stop().await;
}

/// `fetch`, timers, effects, and what a plugin cannot do.
#[tokio::test(flavor = "multi_thread")]
async fn the_things_around_a_plugin() {
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", server.local_addr().unwrap());
    let (send, mut requests) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = server.accept().await.unwrap();
            let mut buf = vec![0; 4096];
            let n = stream.read(&mut buf).await.unwrap();
            let request = String::from_utf8_lossy(&buf[..n]).to_string();
            let body = r#"{"a":[1]}"#;
            let head = "HTTP/1.1 201 Created\r\nX-Two: 1\r\nX-Two: 2\r\nConnection: close";
            let response = format!("{head}\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            stream.write_all(response.as_bytes()).await.unwrap();
            send.send(request).unwrap();
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let body = format!(
        "tool('fetch', async () => {{
           const r = await fetch('{url}/x', {{ method: 'post', headers: {{ 'X-One': 1 }}, body: 'hi' }});
           return [r.ok, r.status, r.headers.get('X-Two'), (await r.json()).a];
         }});
         tool('refused', () => fetch('http://127.0.0.1:1/'));
         tool('timer', () => new Promise((done) => {{
           const id = setTimeout(() => done('wrong'), 10);
           clearTimeout(id);
           setTimeout(done, 20, 'right');
         }}));
         tool('globals', () => [typeof process, typeof require, typeof host, typeof WebSocket]);
         ctx.effect(() => fetch('{url}/undone'));"
    );
    write(
        dir,
        "p/index.ts",
        &requesting("p", &body, json!({"network":[url, "http://127.0.0.1:1"]})),
    );
    write(
        dir,
        "broken/index.js",
        "export const manifest = { name: 'broken', api: 1 }; export default (ctx) => ctx.require('tools.registry')",
    );
    write(
        dir,
        "future/index.js",
        "export const manifest = { name: 'future', api: 2 }; export default () => {}",
    );
    write(dir, "empty/README.md", "");
    let a = app(
        dir,
        FakeLlm::default(),
        js_with(
            dir,
            &format!("[plugin.js-host.grants.p]\nnetwork=['{url}','http://127.0.0.1:1']"),
        ),
    )
    .await;
    assert_eq!(
        a.call("fetch", json!({})).await,
        ok(r#"[true,201,"1, 2",[1]]"#)
    );
    let request = requests.recv().await.unwrap();
    assert!(request.starts_with("POST /x HTTP/1.1\r\n"), "{request}");
    assert!(
        request.contains("x-one: 1\r\n") && request.ends_with("\r\n\r\nhi"),
        "{request}"
    );
    let refused = error(a.call("refused", json!({})).await);
    assert!(refused.contains("127.0.0.1:1"), "{refused}");
    assert_eq!(a.call("timer", json!({})).await, ok("right"));
    let globals = r#"["undefined","undefined","undefined","undefined"]"#;
    assert_eq!(a.call("globals", json!({})).await, ok(globals));
    a.stop().await;
    let request = soon(requests.recv()).await.unwrap();
    assert!(request.starts_with("GET /undone "), "{request}");
}

#[tokio::test(flavor = "multi_thread")]
async fn items_in_the_window() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let body = "
        const ui = ctx.require('ui.registry');
        let count = 0;
        const item = ui.addStatusItem({ text: 'count 0' });
        ui.addCommand({ title: 'Count', shortcut: 'secondary-shift-c', run: ({ session }) => {
          item.update({ text: `count ${++count}` });
          return `in ${session}`;
        } });
        ui.addCommand({ title: 'Fail', run: async () => { throw new Error('no') } });
        ui.addCommand({ title: 'Hide', run: () => item.remove() });
        const button = { type: 'button', label: 'Add', action: { id: 'add', payload: { n: 3 } } };
        let rejected = false;
        try {
          ui.addPanel({ title: 'Missing callback', children: [button] });
        } catch {
          rejected = true;
        }
        if (!rejected) throw new Error('a button without a handler was accepted');
        const panel = ui.addPanel({
          title: 'Counter',
          children: [button],
          run: ({ id, payload, session }) => {
            try {
              panel.update({ title: '' });
              return 'empty title accepted';
            } catch (error) {
              // A rejected update must leave the title intact for this partial update.
            }
            count += payload.n;
            panel.update({ children: [{ type: 'text', text: `count ${count}` }] });
            return `${id} in ${session}`;
          }
        });
        ui.addCommand({ title: 'Close counter', run: () => panel.remove() });";
    write(dir, "p/index.ts", &source("p", body));
    let (send, mut feed) = tokio::sync::mpsc::unbounded_channel();
    let probe = plugin(Manifest::new("feed").requires::<dyn UiFeed>(), move |ctx| {
        let send = send.clone();
        async move {
            let _ = send.send(ctx.require::<dyn UiFeed>()?);
            Ok(())
        }
    });
    let mut plugins = js(dir);
    plugins.push(probe);
    let a = app(dir, FakeLlm::default(), plugins).await;
    let feed = feed.recv().await.unwrap();
    let mut items = feed.subscribe().await.unwrap();
    let all = items.next().await.unwrap();
    assert!(all.iter().all(|item| item.plugin.starts_with("js-host")));
    let run = async |title: &str| {
        let is_it = |item: &DataContribution| matches!(item, DataContribution::Command(c) if c.title == title);
        let item = all.iter().find(|item| is_it(&item.item)).unwrap();
        let DataContribution::Command(command) = &item.item else {
            unreachable!()
        };
        let action = Action {
            session: Some(SessionId::new("s1")),
            ..command.action.clone()
        };
        soon(feed.invoke(item.id.clone(), action)).await
    };
    assert_eq!(run("Count").await, Ok(Some("in s1".to_string())));
    let status = |all: &[contract_ui::Contribution]| {
        all.iter().find_map(|item| match &item.item {
            DataContribution::StatusItem(item) => Some(item.text.clone()),
            _ => None,
        })
    };
    soon(async { while status(&items.next().await.unwrap()).as_deref() != Some("count 1") {} })
        .await;
    assert_eq!(run("Fail").await.unwrap_err().to_string(), "no");
    assert_eq!(run("Hide").await, Ok(None));
    soon(async { while status(&items.next().await.unwrap()).is_some() {} }).await;
    let (id, action) = all
        .iter()
        .find_map(|item| {
            let DataContribution::Panel(panel) = &item.item else {
                return None;
            };
            let [Component::Button { action, .. }] = panel.children.as_slice() else {
                return None;
            };
            Some((item.id.clone(), action.clone()))
        })
        .unwrap();
    assert_eq!(action.id, "add");
    assert_eq!(action.payload, json!({ "n": 3 }));
    let action = Action {
        session: Some(SessionId::new("s2")),
        ..action
    };
    assert_eq!(
        soon(feed.invoke(id.clone(), action)).await,
        Ok(Some("add in s2".to_string()))
    );
    let latest = soon(items.next()).await.unwrap();
    let updated = latest.iter().find(|item| item.id == id).unwrap();
    let DataContribution::Panel(panel) = &updated.item else {
        panic!("expected a panel")
    };
    assert_eq!(panel.title, "Counter");
    assert_eq!(
        panel.children,
        [Component::Text {
            text: "count 4".into()
        }]
    );
    assert_eq!(run("Close counter").await, Ok(None));
    let latest = soon(items.next()).await.unwrap();
    assert!(!latest.iter().any(|item| item.id == id));
    assert_eq!(
        soon(feed.invoke(id, Action::new("add"))).await,
        Err(UiError::NotFound)
    );
    drop((feed, items));
    a.stop().await;
}

/// Run one tool in a fresh creative session. Even with full access, changes need a
/// real one-time approval. Each session sees the plugins of the same host.
async fn creative(
    a: &App,
    id: &str,
    tool: &str,
    args: Value,
    answer: Option<Answer>,
) -> ToolOutput {
    let mut opts = contract_agent::SessionOpts::new(AgentId::new("creative"));
    opts.mode = contract_agent::Mode::Full;
    let session = a.agent.create_session(opts, common::key(id)).await.unwrap();
    a.llm.push([
        Step::Reply(vec![call(id, tool, args.clone())]),
        Step::Reply(vec![text("done")]),
    ]);
    let turn = a.prompt(&session, id).await;
    if let Some(answer) = answer {
        let mut events = a.agent.subscribe(session.clone(), None).await.unwrap();
        let approval = find(&mut events, |item| match item {
            SessionItem::Durable {
                event:
                    SessionEvent::ApprovalRequested {
                        approval,
                        call,
                        offers,
                        ..
                    },
                ..
            } => {
                assert_eq!(call.name, tool);
                assert_eq!(call.arguments, args);
                assert!(offers.is_empty());
                Some(approval)
            }
            _ => None,
        })
        .await;
        a.agent
            .respond(session.clone(), approval, answer)
            .await
            .unwrap();
    }
    assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);
    let log = a.log(&session).await;
    check_log(&log);
    log.into_iter()
        .find_map(|event| match event {
            SessionEvent::ToolResult { output, .. } => Some(output),
            _ => None,
        })
        .unwrap()
}

fn parsed(output: ToolOutput) -> Value {
    assert!(!output.is_error, "{output:?}");
    serde_json::from_str(&output.content).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn creative_prototype_to_installed_plugin() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let a = app(dir, FakeLlm::default(), js(dir)).await;
    let path = dir.join("mh/config/plugins/meter");
    let name = json!({"name":"meter"});
    let code = source(
        "meter",
        "let n: number = 0; console.log('started'); tool('count_up', () => ++n);",
    );
    let load = json!({"name":"meter", "code":code});
    let yes = || Some(Answer::approve());
    assert!(matches!(
        a.call("plugin_list", json!({})).await,
        Err(CallError::NotAllowed(_))
    ));
    let no = creative(
        &a,
        "no",
        "plugin_load",
        load.clone(),
        Some(Answer::reject()),
    )
    .await;
    assert!(no.is_error && !a.has_tool("count_up"));
    let info = parsed(creative(&a, "first", "plugin_load", load.clone(), yes()).await);
    assert_eq!(info["temporary"], true);
    assert!(
        a.llm
            .last_request()
            .tools
            .iter()
            .any(|tool| tool.name == "count_up")
    );
    assert_eq!(a.call("count_up", json!({})).await, ok("1"));
    let read = parsed(creative(&a, "read", "plugin_read", name.clone(), None).await);
    assert_eq!(read["code"], code);
    let bad = source(
        "meter",
        "tool('half', () => 0); throw new Error('broken apply')",
    );
    let error = creative(
        &a,
        "bad",
        "plugin_load",
        json!({"name":"meter", "code":bad}),
        yes(),
    )
    .await;
    assert!(error.is_error && error.content.contains("broken apply"));
    assert!(!a.has_tool("half"));
    assert_eq!(a.call("count_up", json!({})).await, ok("1"));
    let logs = creative(&a, "logs", "plugin_logs", name.clone(), None).await;
    assert!(logs.content.contains("started") && logs.content.contains("broken apply"));
    let edited = code.replace("= 0;", "= 10;");
    let update = json!({"name":"meter", "code":edited});
    let next = parsed(creative(&a, "edit", "plugin_load", update, yes()).await);
    assert_ne!(info["revision"], next["revision"]);
    let list = parsed(creative(&a, "list", "plugin_list", json!({}), None).await);
    assert_eq!(list, json!([next]));
    let save = |v: &Value| json!({"name":"meter", "revision":v["revision"]});
    let stale = creative(&a, "stale", "plugin_save", save(&info), yes()).await;
    assert!(stale.is_error && stale.content.contains("revision"));
    let rejected = creative(
        &a,
        "reject",
        "plugin_save",
        save(&next),
        Some(Answer::reject()),
    )
    .await;
    assert!(rejected.is_error && !path.exists());
    assert_eq!(a.call("count_up", json!({})).await, ok("11"));
    parsed(creative(&a, "save", "plugin_save", save(&next), yes()).await);
    assert_eq!(
        std::fs::read_to_string(path.join("index.ts")).unwrap(),
        edited
    );
    tokio::time::sleep(Duration::from_millis(850)).await;
    assert_eq!(a.call("count_up", json!({})).await, ok("12"));
    assert!(
        creative(&a, "over", "plugin_load", load, yes())
            .await
            .is_error
    );
    write(
        dir,
        "meter/index.ts",
        &source("meter", "tool('count_up', () => 'disk')"),
    );
    a.answers("count_up", "disk").await;
    a.stop().await;
    let restarted = app(dir, FakeLlm::default(), js(dir)).await;
    assert_eq!(restarted.call("count_up", json!({})).await, ok("disk"));
    restarted.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn creative_unloads_a_draft_and_refuses_unsafe_saves() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let a = app(
        dir,
        FakeLlm::default(),
        js_with(
            dir,
            "drafts=['demo']\n[plugin.js-host.grants.demo]\nevents=['tool.before']",
        ),
    )
    .await;
    let yes = || Some(Answer::approve());
    let code = r#"import {approve} from 'mh';
        export const manifest = {name:'demo', api:1, permissions:{events:['tool.before']}, requires:['tools.registry']};
        export default ctx => {
          ctx.require('tools.registry').register({name:'temporary', description:'test', parameters:{type:'object'}, sideEffect:false,run:()=>42});
          ctx.on('tool.before', e => approve(e));
        }"#;
    let load = |name: &str| json!({"name":name,"code":code,"language":"js", "permissions":{"events":["tool.before"]}});
    for (id, name) in [
        ("escape", "../x"),
        ("reserved", "node_modules"),
        ("mismatch", "different"),
    ] {
        assert!(
            creative(&a, id, "plugin_load", load(name), yes())
                .await
                .is_error
        );
    }
    let info = parsed(creative(&a, "js", "plugin_load", load("demo"), yes()).await);
    assert_eq!(a.call("temporary", json!({})).await, ok("42"));
    // A draft handler cannot grant approval to a shell command. This call has no
    // real session in which approval can be requested.
    assert!(matches!(
        a.call("shell", json!({"command":"echo hi"})).await,
        Err(CallError::Rejected(_))
    ));
    let args = json!({"name":"demo","revision":info["revision"]});
    let path = dir.join("mh/config/plugins/demo");
    std::fs::create_dir(&path).unwrap();
    assert!(
        creative(&a, "collision", "plugin_save", args.clone(), yes())
            .await
            .is_error
    );
    assert!(!path.join("index.js").exists());
    std::fs::remove_dir(path).unwrap();
    parsed(creative(&a, "remove", "plugin_unload", args, yes()).await);
    assert!(!a.has_tool("temporary"));
    assert_eq!(
        parsed(creative(&a, "empty", "plugin_list", json!({}), None).await),
        json!([])
    );
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn secret_grants_are_scoped_to_the_reviewed_plugin_and_revocable() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let policy = r#"
        drafts = ['meter']
        [plugin.js-host.secrets.usage]
        url = 'https://example.invalid/usage'
        key_file = 'dummy-key'
        [plugin.js-host.grants.meter]
        secrets = ['usage']
        tools = ['shell']
        approve = true
    "#;
    let requested = json!({"secrets":["usage"]});
    let body = "tool('meter_result', ({alias}) => ctx.secrets.request(alias));";
    let code = requesting("meter", body, requested.clone());
    // This directory cannot claim meter's permissions by using its manifest name.
    write(
        dir,
        "other/index.ts",
        &requesting("meter", "tool('other', () => 1)", requested.clone()),
    );
    let a = app(dir, FakeLlm::default(), js_with(dir, policy)).await;
    assert!(!a.has_tool("other"));
    let profile = parsed(
        creative(
            &a,
            "policy",
            "plugin_permissions",
            json!({"name":"meter"}),
            None,
        )
        .await,
    );
    assert_eq!(profile["draft"]["secrets"], json!(["usage"]));
    assert_eq!(profile["draft"]["tools"], json!([]));
    assert_eq!(profile["draft"]["approve"], false);
    assert!(!profile.to_string().contains("dummy-key"));
    assert!(!profile.to_string().contains("example.invalid"));
    let yes = || Some(Answer::approve());
    let mismatch = creative(
        &a,
        "hidden",
        "plugin_load",
        json!({"name":"meter","code":code}),
        yes(),
    )
    .await;
    assert!(mismatch.is_error && mismatch.content.contains("must match"));
    assert!(!a.has_tool("meter_result"));
    let args = json!({"name":"meter", "code":code, "permissions":requested});
    let info = parsed(creative(&a, "reviewed", "plugin_load", args, yes()).await);
    // No key is configured; an ungranted alias fails before credential lookup.
    let result = error(a.call("meter_result", json!({"alias":"usage"})).await);
    assert!(result.contains("credential unavailable"), "{result}");
    let other = error(a.call("meter_result", json!({"alias":"another"})).await);
    assert!(other.contains("not granted"), "{other}");
    let over = json!({"tools":["shell"]});
    let change =
        json!({"name":"meter", "code":requesting("meter",body,over.clone()), "permissions":over});
    let denied = creative(&a, "expand", "plugin_load", change, yes()).await;
    assert!(denied.is_error && denied.content.contains("permission denied"));
    assert!(a.has_tool("meter_result"));
    let save = json!({"name":"meter","revision":info["revision"]});
    parsed(creative(&a, "save-reviewed", "plugin_save", save, yes()).await);
    a.stop().await;
    let installed = app(dir, FakeLlm::default(), js_with(dir, policy)).await;
    assert!(installed.has_tool("meter_result"));
    installed.stop().await;
    let revoked = app(dir, FakeLlm::default(), js(dir)).await;
    assert!(!revoked.has_tool("meter_result"));
    revoked.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn no_implicit_host_permissions_even_if_the_profile_allows_them() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let body = r#"
        manifest.permissions = {tools:['shell'],events:['tool.after'],secrets:['private']};
        tool('read_key', () => ctx.secrets.request('private'));
        tool('try_shell', (_, cx) => cx.call('shell', {command:'echo not-run'}));
        tool('try_event', () => ctx.on('tool.after', () => {}));
        tool('try_agent', () => ctx.require('agent.registry').register({id:'new-agent',description:'d',systemPrompt:'p'}));
        tool('try_network', () => fetch('http://127.0.0.1:1'));
    "#;
    write(dir, "plain/index.ts", &source("plain", body));
    let grants = r#"
        [plugin.js-host.grants.plain]
        events = ['tool.after']
        network = ['http://127.0.0.1:1']
        secrets = ['private']
        tools = ['shell']
        agents = true
        [plugin.js-host.secrets.private]
        key_file = 'not-present'
        url = 'https://example.invalid/usage'
    "#;
    let a = app(dir, FakeLlm::default(), js_with(dir, grants)).await;
    for tool in ["read_key", "try_event", "try_agent", "try_network"] {
        let why = error(a.call(tool, json!({})).await);
        assert!(why.contains("not granted"), "{tool}: {why}");
    }
    let why = error(a.call("try_shell", json!({})).await);
    assert!(why.contains("shell"), "{why}");
    // A direct call from the creative agent cannot use the shell either.
    let output = creative(
        &a,
        "direct",
        "shell",
        json!({"command":"echo not-run"}),
        None,
    )
    .await;
    assert!(output.is_error);
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn fetch_is_bound_to_the_exact_origin_and_never_follows_redirects() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", server.local_addr().unwrap());
    let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other = format!("http://{}", target.local_addr().unwrap());
    let body = "tool('http_probe', async ({url,headers}) => (await fetch(url,{headers})).status);";
    write(
        dir,
        "probe/index.ts",
        &requesting("probe", body, json!({"network":[url]})),
    );
    let policy = format!("[plugin.js-host.grants.probe]\nnetwork=['{url}']");
    let a = app(dir, FakeLlm::default(), js_with(dir, &policy)).await;
    for blocked in [
        other.clone(),
        url.replace("http:", "https:"),
        url.replace("://", "://user@"),
    ] {
        let why = error(a.call("http_probe", json!({"url":blocked})).await);
        assert!(why.contains("not granted"), "{why}");
    }
    assert!(
        error(
            a.call("http_probe", json!({"url":url,"headers":{"HoSt":"other"}}))
                .await
        )
        .contains("host")
    );
    let serve = async {
        let (mut stream, _) = server.accept().await.unwrap();
        let mut input = [0; 4];
        stream.read_exact(&mut input).await.unwrap();
        assert_eq!(&input, b"GET ");
        let response = format!(
            "HTTP/1.1 302 Found\r\nLocation: {other}/elsewhere\r\nContent-Length: 0\r\n\r\n"
        );
        stream.write_all(response.as_bytes()).await.unwrap();
    };
    let ((), result) =
        soon(async { tokio::join!(serve, a.call("http_probe", json!({"url":url}))) }).await;
    assert_eq!(result, ok("302"));
    assert!(
        tokio::time::timeout(Duration::from_millis(30), target.accept())
            .await
            .is_err()
    );
    a.stop().await;
}
