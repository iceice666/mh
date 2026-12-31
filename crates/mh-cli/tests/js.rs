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
    let paths = Paths::under(&dir.join("mh"));
    std::fs::create_dir_all(&paths.config).unwrap();
    let names = r#"["js-host", "contrib-core", "tool-shell", "approval-default"]"#;
    let profile = format!("[profile]\nplugins = {names}\n[plugin.js-host]\n{SETTINGS}\n");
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
    format!(
        r#"
        import {{ reject, approve, type Context }} from "mh";
        export const manifest = {{
          name: "{name}",
          api: 1,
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
    let a = app(dir.path(), llm, js(dir.path())).await;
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
    write(dir, "b/index.ts", &source("b", body));
    let start = Instant::now();
    let a = app(dir, FakeLlm::default(), js(dir)).await;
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
    write(dir, "p/index.ts", &source("p", body));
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
    let mut plugins = js(dir);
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
    write(dir, "p/index.ts", &source("p", body));
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![
            call("1", "outer", json!({ "command": "echo hi" })),
            call("2", "outer", json!({ "command": "echo no" })),
        ]),
        Step::Reply(vec![text("done")]),
    ]);
    let a = app(dir, llm, js(dir)).await;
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
    write(dir, "p/index.ts", &source("p", body));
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
    let a = app(dir, llm, js(dir)).await;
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
    write(dir, "p/index.ts", &source("p", &body));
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
    let a = app(dir, FakeLlm::default(), js(dir)).await;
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
