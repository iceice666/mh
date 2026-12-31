//! `run_script`.

mod common;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use approval_default::ApprovalDefault;
use common::{App, FakeLlm, Step, app, call, check_log, find, plugin, soon, text};
use contract_agent::{AgentId, Answer, SessionEvent, SessionId, SessionItem, TurnOutcome};
use contract_llm::Message;
use contract_session::{ToolCallId, TurnId};
use contract_tools::{ProgressSink, ToolBefore, ToolCall, ToolCx, ToolFilter, ToolOutput};
use mh_core::{CancellationToken, Intercept, Manifest, Plugin};
use ptc_quickjs::{Limits, PtcQuickjs};
use serde_json::json;
use tool_shell::ToolShell;

/// Short limits, so that the tests are quick.
fn limits() -> Limits {
    Limits {
        engine: js_engine::Limits {
            memory: 32 << 20,
            cpu: Duration::from_millis(250),
            ..js_engine::Limits::default()
        },
        total: Duration::from_millis(600),
        calls: 5,
    }
}

fn plugins() -> Vec<Arc<dyn Plugin>> {
    vec![
        Arc::new(PtcQuickjs::with_limits(limits())),
        Arc::new(ToolShell::default()),
        Arc::new(ApprovalDefault),
    ]
}

fn cx(dir: &Path) -> ToolCx {
    ToolCx {
        session: SessionId::new("s"),
        agent: AgentId::new("default"),
        turn: TurnId::new("t"),
        cwd: dir.join("work").canonicalize().unwrap(),
        allowed: ToolFilter::All,
        cancel: CancellationToken::new(),
        progress: ProgressSink::new(|_| {}),
        parent: None,
        policy: contract_tools::Policy::default(),
    }
}

impl App {
    /// Runs a script as the model would.
    async fn script(&self, dir: &Path, code: &str) -> ToolOutput {
        let call = ToolCall {
            id: ToolCallId::new("c"),
            name: "run_script".into(),
            arguments: json!({ "code": code }),
        };
        let result = soon(self.services.tools.call(call, cx(dir))).await;
        result.unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn three_calls_give_one_result() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let code = "const names = (await tools.list_dir({ path: null })).split('\\n');\n\
                const texts = await Promise.all(names.map((path) => tools.read_file({ path })));\n\
                console.log(texts.length, 'files');\n\
                return texts.map((text) => text.length);";
    llm.push([
        Step::Reply(vec![call("1", "run_script", json!({ "code": code }))]),
        Step::Reply(vec![text("done")]),
    ]);
    let a = app(dir.path(), llm, plugins()).await;
    std::fs::write(dir.path().join("work/a.txt"), "12345").unwrap();
    std::fs::write(dir.path().join("work/b.txt"), "123").unwrap();
    let session = a.session("s").await;
    let turn = a.prompt(&session, "go").await;
    assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);
    check_log(&a.log(&session).await);
    let messages = a.llm.last_request().messages;
    let results: Vec<_> = messages
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .collect();
    let expected = "[5,3]\n\nconsole.log:\n2 files\n\ntools called: list_dir, read_file (2 times)";
    assert_eq!(results, [expected]);
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_waits_for_approvals() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let code = "const good = await tools.shell({ command: 'echo it-ran' });\n\
                try { await tools.shell({ command: 'echo no' }); return 'both' }\n\
                catch (error) { return good + error.message }";
    llm.push([
        Step::Reply(vec![call("1", "run_script", json!({ "code": code }))]),
        Step::Reply(vec![text("done")]),
    ]);
    let a = app(dir.path(), llm, plugins()).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "go").await;
    let mut events = a.agent.subscribe(session.clone(), None).await.unwrap();
    for answer in [Answer::approve(), Answer::reject()] {
        let approval = find(&mut events, |item| match item {
            SessionItem::Durable {
                event: SessionEvent::ApprovalRequested { approval, .. },
                ..
            } => Some(approval),
            _ => None,
        })
        .await;
        // Longer than the limit for the whole script.
        tokio::time::sleep(limits().total + Duration::from_millis(300)).await;
        let respond = a.agent.respond(session.clone(), approval, answer);
        respond.await.unwrap();
    }
    assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);
    let Some(Message::ToolResult {
        content, is_error, ..
    }) = a.llm.last_request().messages.pop()
    else {
        panic!()
    };
    assert!(!is_error, "{content}");
    assert!(
        content.contains("it-ran") && content.contains("reject"),
        "{content}"
    );
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_cannot_break_its_limits() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let a = app(dir, FakeLlm::default(), plugins()).await;
    for (code, reason) in [
        ("for (;;) {}", "stopped: it ran for more than 250ms"),
        (
            "const a = []; for (;;) a.push(new Array(1000).fill(1))",
            "more than 32 MB",
        ),
        ("await new Promise(() => {})", "longer than 600ms"),
        ("null.x", "TypeError: cannot read property 'x' of null"),
        ("return [", "SyntaxError"),
        ("await tools.run_script({ code: '' })", "not a function"),
        ("setTimeout(() => {}, 1)", "setTimeout is not defined"),
        ("const x = {}; x.x = x; return x", "circular reference"),
    ] {
        let output = a.script(dir, code).await;
        assert!(output.is_error, "{code}: {output:?}");
        assert!(
            output.content.contains(reason),
            "{code}: {}",
            output.content
        );
    }
    // The place in the script.
    let output = a.script(dir, "\n\nnull.x").await;
    assert!(output.content.contains(":3:"), "{}", output.content);

    // After the last call that is allowed, every call throws.
    let code = "let errors = 0;\n\
                for (let i = 0; i < 8; i++) {\n\
                  try { await tools.list_dir({ path: null }) } catch { errors++ }\n\
                }\n\
                console.log('x'.repeat(10));\n\
                return errors";
    let output = a.script(dir, code).await;
    let expected = "3\n\nconsole.log:\nxxxxxxxxxx\n\ntools called: list_dir (5 times)";
    assert_eq!(output, ToolOutput::ok(expected));

    // A long result is cut, and the whole one is kept.
    let output = a.script(dir, "return 'y'.repeat(100_000)").await;
    assert!(output.full.is_some() && output.content.len() < 70_000);
    let output = a
        .script(
            dir,
            "for (let i = 0; i < 3; i++) console.log('z'.repeat(500_000))",
        )
        .await;
    assert!(output.full.is_some());
    a.stop().await;
}

/// Threads that the engine cannot interrupt.
#[tokio::test(flavor = "multi_thread")]
async fn there_are_not_too_many_stuck_scripts() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let a = app(dir, FakeLlm::default(), plugins()).await;
    // One call of a built-in function that takes a few seconds.
    let stuck =
        "const big = Array.from({ length: 2e5 }, (_, i) => i); for (;;) JSON.stringify(big)";
    let start = Instant::now();
    let outputs = futures_util::future::join_all((0..4).map(|_| a.script(dir, stuck))).await;
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
    assert!(outputs.iter().all(|output| output.is_error));
    let output = a.script(dir, "return 1").await;
    assert!(output.is_error);
    assert!(
        output.content.contains("4 earlier scripts"),
        "{}",
        output.content
    );
    // The unloading does not wait for them.
    let start = Instant::now();
    a.stop().await;
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "{:?}",
        start.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_broken_handler_fails_the_whole_script() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let code = "try { await tools.list_dir({ path: null }) } catch {} return 'fine'";
    llm.push([Step::Reply(vec![call(
        "1",
        "run_script",
        json!({ "code": code }),
    )])]);
    let broken = plugin(Manifest::new("broken"), |ctx| async move {
        let handler = |event: ToolBefore| async move {
            anyhow::ensure!(event.call.name != "list_dir", "a bug");
            Ok(Intercept::Continue(event))
        };
        ctx.on::<ToolBefore>(handler)?;
        Ok(())
    });
    let mut plugins = plugins();
    plugins.push(broken);
    let a = app(dir.path(), llm, plugins).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "go").await;
    match a.ended(&session, &turn).await {
        TurnOutcome::Failed { reason } => assert!(reason.contains("a bug"), "{reason}"),
        other => panic!("{other:?}"),
    }
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_turn_stops_the_script_and_its_tool() {
    let dir = tempfile::tempdir().unwrap();
    let llm = FakeLlm::default();
    let code = "await tools.shell({ command: 'touch started; sleep 2; touch ended' })";
    llm.push([Step::Reply(vec![call(
        "1",
        "run_script",
        json!({ "code": code }),
    )])]);
    let count = Arc::new(AtomicUsize::new(0));
    let yes = {
        let count = count.clone();
        plugin(Manifest::new("yes"), move |ctx| {
            let count = count.clone();
            async move {
                let handler = move |mut event: ToolBefore| {
                    count.fetch_add(1, Ordering::SeqCst);
                    event.approve("yes");
                    async move { Ok(Intercept::Continue(event)) }
                };
                ctx.on::<ToolBefore>(handler)?;
                Ok(())
            }
        })
    };
    let mut plugins = plugins();
    plugins.push(yes);
    let a = app(dir.path(), llm, plugins).await;
    let session = a.session("s").await;
    let turn = a.prompt(&session, "go").await;
    soon(async {
        while !dir.path().join("work/started").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    a.agent.cancel(turn.clone()).await.unwrap();
    let outcome = a.ended(&session, &turn).await;
    assert!(
        matches!(outcome, TurnOutcome::Cancelled { .. }),
        "{outcome:?}"
    );
    check_log(&a.log(&session).await);
    assert_eq!(count.load(Ordering::SeqCst), 2);
    tokio::time::sleep(Duration::from_millis(2300)).await;
    assert!(!dir.path().join("work/ended").exists());
    a.stop().await;
}
