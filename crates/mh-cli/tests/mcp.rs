//! Local MCP acceptance tests: real subprocesses, profile, registry and approval policy.
mod common;

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use contract_agent::{Answer, ApprovalRequest, Approvals};
use contract_session::{AgentId, SessionId, ToolCallId, TurnId};
use contract_tools::{
    CallError, Effect, Mode, Policy, ProgressSink, ToolCall, ToolCx, ToolFilter, ToolOutput,
    ToolRegistry,
};
use mh_cli::{BUILT_IN_PROFILES, Host, Table, build, launch};
use mh_core::{CancellationToken, Manifest, Runtime, async_trait};
use mh_profile::{Paths, Profiles};
use rustix::process::{Pid, test_kill_process};
use serde_json::json;
use tokio::sync::mpsc;

struct Deny;
#[async_trait]
impl Approvals for Deny {
    async fn request(&self, request: ApprovalRequest) -> contract_agent::Result<Answer> {
        assert_eq!(request.call.name, "mcp__one__echo");
        Ok(Answer::reject())
    }
}

fn config(dir: &Path, ids: &[&str]) -> String {
    let mut text =
        String::from("[profile]\nplugins=['tools-core','tool-mcp','approval-default']\n");
    for id in ids {
        let limit = if matches!(*id, "stall" | "slow") {
            1000
        } else {
            5000
        };
        text.push_str(&format!(
            r#"
[[plugin.tool-mcp.servers]]
id='{id}'
command='/bin/sh'
args=[{script:?},'{id}',{log:?}]
env=['PATH']
timeout_ms={limit}
"#,
            script = dir.join("server.sh"),
            log = dir.join(id)
        ));
    }
    text
}

fn profiles(paths: &Paths) -> Profiles {
    Profiles {
        builtin: BUILT_IN_PROFILES,
        dir: paths.config.clone(),
    }
}

async fn start(dir: &Path, ids: &[&str]) -> (Runtime, Arc<dyn ToolRegistry>) {
    let paths = Paths::under(dir);
    paths.create().unwrap();
    fs::write(dir.join("server.sh"), include_str!("mcp/server.sh")).unwrap();
    fs::write(paths.config.join("test.toml"), config(dir, ids)).unwrap();
    let profile = profiles(&paths).read("test").unwrap();
    let runtime = Runtime::new();
    let host = Host::new(paths, dir.into(), runtime.clone());
    let mut plugins = build(&Table::built_in(), &profile, &host, |_| true).unwrap();
    let (send, mut found) = mpsc::unbounded_channel();
    let manifest = Manifest::new("probe")
        .requires::<dyn ToolRegistry>()
        .provides::<dyn Approvals>();
    plugins.push(common::plugin(manifest, move |ctx| {
        let send = send.clone();
        async move {
            ctx.provide::<dyn Approvals>(Arc::new(Deny))?;
            send.send(ctx.require::<dyn ToolRegistry>()?).unwrap();
            Ok(())
        }
    }));
    let runtime = common::soon(launch(runtime, plugins)).await.unwrap();
    (runtime, found.recv().await.unwrap())
}

fn cx() -> ToolCx {
    ToolCx {
        session: SessionId::new("s"),
        agent: AgentId::new("default"),
        turn: TurnId::new("t"),
        cwd: "/".into(),
        allowed: ToolFilter::All,
        cancel: CancellationToken::new(),
        progress: ProgressSink::new(|_| {}),
        parent: None,
        policy: Policy::fixed(Mode::Full, vec![]),
    }
}
fn call(server: &str, action: &str) -> ToolCall {
    ToolCall {
        id: ToolCallId::new("c"),
        name: format!("mcp__{server}__echo"),
        arguments: json!({"action":action}),
    }
}
async fn run(tools: &dyn ToolRegistry, server: &str, action: &str) -> ToolOutput {
    common::soon(tools.call(call(server, action), cx()))
        .await
        .unwrap()
}
async fn gone(dir: &Path, id: &str) {
    let pid = fs::read_to_string(dir.join(format!("{id}.pid"))).unwrap();
    let pid = Pid::from_raw(pid.trim().parse().unwrap()).unwrap();
    common::soon(async {
        while test_kill_process(pid).is_ok() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
}

#[tokio::test]
async fn two_servers_approval_pagination_and_unload() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let (runtime, tools) = start(dir, &["one", "two", "broken", "stall"]).await;
    let list = tools.list(&ToolFilter::All);
    assert_eq!(list.len(), 5, "{list:?}");
    for server in ["one", "two"] {
        let tool = list
            .iter()
            .find(|t| t.name == call(server, "ok").name)
            .unwrap();
        assert_eq!(tool.effect, Effect::Any);
        assert!(!tool.concurrent);
        assert_eq!(tool.parameters["properties"]["action"]["type"], "string");
    }
    let mut denied = cx();
    denied.policy = Policy::fixed(Mode::AcceptEdits, vec![]);
    assert!(matches!(
        tools.call(call("one", "ok"), denied).await,
        Err(CallError::Rejected(_))
    ));
    let mut creative = cx();
    creative.agent = AgentId::new("creative");
    assert!(matches!(
        tools.call(call("one", "ok"), creative).await,
        Err(CallError::NotAllowed(_))
    ));
    assert!(!dir.join("one").exists());
    for server in ["one", "two"] {
        assert!(run(&*tools, server, "fail").await.is_error);
        assert!(run(&*tools, server, "error").await.is_error);
        let output = run(&*tools, server, "ok").await;
        assert_eq!(output, ToolOutput::ok(format!("{server}\n{{\"ok\":true}}")));
    }
    runtime.disable("tool-mcp").await.unwrap();
    for id in ["one", "two", "broken", "stall"] {
        gone(dir, id).await;
    }
    let list = tools.list(&ToolFilter::All);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "read_output");
    runtime.shutdown().await;
}

#[tokio::test]
async fn failed_calls_are_never_replayed() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let (runtime, tools) = start(
        dir,
        &[
            "malformed",
            "wrong",
            "large",
            "crash",
            "slow",
            "cancel",
            "good",
            "unload",
        ],
    )
    .await;
    for server in [
        "malformed",
        "wrong",
        "large",
        "crash",
        "slow",
        "cancel",
        "unload",
    ] {
        if matches!(server, "cancel" | "unload") {
            let cx = cx();
            let token = cx.cancel.clone();
            let registry = tools.clone();
            let running =
                tokio::spawn(async move { registry.call(call(server, "hang"), cx).await });
            common::soon(async {
                while !dir.join(server).exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await;
            if server == "unload" {
                runtime.disable("tool-mcp").await.unwrap();
                assert!(running.await.unwrap().is_err());
                gone(dir, server).await;
                break;
            }
            token.cancel();
            assert!(
                running
                    .await
                    .unwrap()
                    .unwrap()
                    .content
                    .contains("cancelled")
            );
        } else {
            let output = run(
                &*tools,
                server,
                if server == "slow" { "hang" } else { server },
            )
            .await;
            assert!(output.is_error);
            if server == "slow" {
                assert!(output.content.contains("timed out"));
            }
        }
        gone(dir, server).await;
        if matches!(server, "slow" | "cancel") {
            assert_eq!(
                fs::read_to_string(dir.join(format!("{server}.cancel"))).unwrap(),
                "true\n"
            );
        }
        assert!(run(&*tools, server, "ok").await.is_error);
        assert_eq!(fs::read_to_string(dir.join(server)).unwrap(), "call\n");
        assert!(!run(&*tools, "good", "ok").await.is_error);
        let builtin = ToolCall {
            name: "read_output".into(),
            ..call(server, "ok")
        };
        assert!(tools.call(builtin, cx()).await.is_ok());
    }
    runtime.shutdown().await;
}

#[test]
fn launch_requires_a_trusted_file_and_explicit_valid_settings() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let paths = Paths::under(dir);
    paths.create().unwrap();
    let files = profiles(&paths);
    let host = Host::new(paths, dir.into(), Runtime::new());
    let file = files.dir.join("test.toml");
    let valid = config(dir, &["one"]);
    let accepts = |text: &str| {
        build(
            &Table::built_in(),
            &files.parse("test", text).unwrap(),
            &host,
            |_| true,
        )
        .is_ok()
    };
    assert!(!accepts(&valid));
    for invalid in [
        valid.replace("/bin/sh", "sh"),
        config(dir, &["one", "one"]),
        valid.replace("PATH", "*"),
        valid.replace("5000", "0"),
        format!("{valid}url='http://example.org'\n"),
    ] {
        fs::write(&file, &invalid).unwrap();
        assert!(!accepts(&invalid));
    }
    fs::write(&file, &valid).unwrap();
    assert!(accepts(&valid));
    assert!(!accepts(&valid.replace("one", "two")));
    fs::set_permissions(&file, fs::Permissions::from_mode(0o666)).unwrap();
    assert!(!accepts(&valid));
    fs::remove_file(&file).unwrap();
    let repo = dir.join("repo.toml");
    fs::write(&repo, &valid).unwrap();
    symlink(repo, file).unwrap();
    assert!(!accepts(&valid));
    for (_, text) in BUILT_IN_PROFILES {
        assert!(!text.contains("tool-mcp"));
    }
}

#[tokio::test]
async fn read_only_hint_does_not_add_mcp_to_explore() {
    use common::{FakeLlm, Step, app, key, text};
    use contract_agent::{SessionOpts, TurnOutcome};
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let paths = Paths::under(&dir.join("mh"));
    paths.create().unwrap();
    fs::write(dir.join("server.sh"), include_str!("mcp/server.sh")).unwrap();
    fs::write(paths.config.join("test.toml"), config(dir, &["one"])).unwrap();
    let profile = profiles(&paths).read("test").unwrap();
    let host = Host::new(paths, dir.into(), Runtime::new());
    let mut plugins = build(&Table::built_in(), &profile, &host, |name| {
        name == "tool-mcp"
    })
    .unwrap();
    plugins.push(Arc::new(tool_task::ToolTask));
    let llm = FakeLlm::default();
    llm.push([
        Step::Reply(vec![text("Done")]),
        Step::Reply(vec![text("Done")]),
    ]);
    let a = app(dir, llm.clone(), plugins).await;
    for agent in ["default", "explore"] {
        let session = a
            .agent
            .create_session(SessionOpts::new(AgentId::new(agent)), key(agent))
            .await
            .unwrap();
        let turn = a.prompt(&session, "look").await;
        assert_eq!(a.ended(&session, &turn).await, TurnOutcome::Completed);
        let offered = llm
            .last_request()
            .tools
            .iter()
            .any(|tool| tool.name == "mcp__one__echo");
        assert_eq!(offered, agent == "default");
    }
    a.stop().await;
    gone(dir, "one").await;
}
