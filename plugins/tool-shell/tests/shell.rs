//! Real commands.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use contract_session::{AgentId, SessionId, ToolCallId, TurnId};
use contract_tools::{
    CallError, Effect, Policy, ProgressSink, RegisterError, ShellLaunch, ShellWrapper, ToolCall,
    ToolCx, ToolDef, ToolFilter, ToolInfo, ToolOutput, ToolRegistry,
};
use mh_core::{CancellationToken, Context, Intercept, Manifest, Plugin, Runtime, async_trait};
use serde_json::{Value, json};
use tool_shell::ToolShell;

#[derive(Clone, Default)]
struct Registry(Arc<Mutex<Option<ToolDef>>>);

#[async_trait]
impl ToolRegistry for Registry {
    fn register(&self, _: &Context, tool: ToolDef) -> Result<(), RegisterError> {
        *self.0.lock().unwrap() = Some(tool);
        Ok(())
    }

    fn list(&self, _: &ToolFilter) -> Vec<ToolInfo> {
        unreachable!()
    }

    async fn call(&self, _: ToolCall, _: ToolCx) -> Result<ToolOutput, CallError> {
        unreachable!()
    }
}

#[async_trait]
impl Plugin for Registry {
    fn manifest(&self) -> Manifest {
        Manifest::new("registry").provides::<dyn ToolRegistry>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        ctx.provide::<dyn ToolRegistry>(Arc::new(self.clone()))?;
        Ok(())
    }
}

struct Launcher(&'static str, &'static [&'static str]);

#[async_trait]
impl Plugin for Launcher {
    fn manifest(&self) -> Manifest {
        Manifest::new("launcher")
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let Self(program, args) = *self;
        ctx.on::<ShellLaunch>(move |mut launch: ShellLaunch| async move {
            launch.wrapper = Some(ShellWrapper {
                program: program.into(),
                args: args.iter().map(Into::into).collect(),
            });
            Ok(Intercept::Continue(launch))
        })?;
        Ok(())
    }
}

struct Shell {
    dir: tempfile::TempDir,
    _runtime: Runtime,
    tool: ToolDef,
}

async fn shell() -> Shell {
    shell_with(None).await
}

async fn shell_with(wrapper: Option<Launcher>) -> Shell {
    let registry = Registry::default();
    let runtime = Runtime::new();
    runtime.add(Arc::new(registry.clone())).unwrap();
    runtime.add(Arc::new(ToolShell::default())).unwrap();
    if let Some(wrapper) = wrapper {
        runtime.add(Arc::new(wrapper)).unwrap();
    }
    runtime.start().await.unwrap();
    let tool = registry.0.lock().unwrap().take().unwrap();
    assert_eq!(tool.effect, Effect::Any);
    Shell {
        dir: tempfile::tempdir().unwrap(),
        _runtime: runtime,
        tool,
    }
}

impl Shell {
    /// The output, and what came as progress.
    async fn run(&self, arguments: Value) -> (ToolOutput, String) {
        let shown = Arc::new(Mutex::new(String::new()));
        let seen = shown.clone();
        let cx = ToolCx {
            session: SessionId::new("s"),
            agent: AgentId::new("a"),
            turn: TurnId::new("t"),
            cwd: self.dir.path().canonicalize().unwrap(),
            allowed: ToolFilter::All,
            cancel: CancellationToken::new(),
            progress: ProgressSink::new(move |text| seen.lock().unwrap().push_str(&text)),
            parent: None,
            policy: Policy::default(),
        };
        let call = ToolCall {
            id: ToolCallId::new("c"),
            name: "shell".into(),
            arguments,
        };
        let output = self.tool.run.call((call, cx)).await.unwrap();
        let shown = shown.lock().unwrap().clone();
        (output, shown)
    }

    async fn command(&self, command: &str) -> (ToolOutput, String) {
        self.run(json!({"command": command})).await
    }
}

/// Whether the process whose pid is in the file still runs.
fn is_running(file: &Path) -> bool {
    let pid = std::fs::read_to_string(file).unwrap();
    let check = std::process::Command::new("kill")
        .args(["-0", pid.trim()])
        .stderr(std::process::Stdio::null())
        .status();
    check.unwrap().success()
}

async fn until_dead(file: &Path) {
    let start = Instant::now();
    while is_running(file) {
        assert!(start.elapsed() < Duration::from_secs(10), "it still runs");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_output_of_a_command() {
    let shell = shell().await;
    let cwd = shell.dir.path().canonicalize().unwrap();
    let cwd = cwd.display();
    for (command, expected) in [
        ("echo a; echo b >&2; echo c", "a\nb\nc\n"),
        ("pwd", &*format!("{cwd}\n")),
        ("printf 'ä€'", "ä€"),
        ("true", "[no output]"),
        // There is no input to wait for.
        ("cat", "[no output]"),
    ] {
        let (output, shown) = shell.command(command).await;
        assert_eq!(output, ToolOutput::ok(expected), "{command}");
        if expected != "[no output]" {
            assert_eq!(shown, expected);
        }
    }
    for (command, expected) in [
        ("echo a; exit 3", "a\n[exit code 3]"),
        ("printf a; false", "a\n[exit code 1]"),
        ("kill -9 $$", "[ended by signal 9]"),
    ] {
        let (output, _) = shell.command(command).await;
        assert_eq!(output, ToolOutput::error(expected), "{command}");
    }
    let (output, _) = shell.run(json!({"cmd": "x"})).await;
    assert!(output.is_error && output.content.contains("the arguments are wrong"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_launcher_wraps_but_does_not_rewrite_the_command() {
    let shell = shell_with(Some(Launcher("/usr/bin/env", &["MH_SHELL_TEST=ready"]))).await;
    let command = r#"printf '%s' "${MH_SHELL_TEST:-plain} 'literal'""#;
    let (output, _) = shell.command(command).await;
    assert_eq!(output, ToolOutput::ok("ready 'literal'"));

    shell._runtime.disable("launcher").await.unwrap();
    let (output, _) = shell.command(command).await;
    assert_eq!(output, ToolOutput::ok("plain 'literal'"));

    let shell = shell_with(Some(Launcher("/usr/bin/false", &[]))).await;
    let (output, _) = shell.command("echo should-not-run").await;
    assert_eq!(output, ToolOutput::error("[exit code 1]"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_output_does_not_block_the_command() {
    let shell = shell().await;
    let command = "head -c 20000000 /dev/zero | tr '\\0' x; echo end > done";
    let (output, _) = shell.command(command).await;
    assert!(!output.is_error);
    assert!(output.content.ends_with("bytes was dropped]"));
    assert!(output.content.len() < 17 * 1024 * 1024);
    assert!(shell.dir.path().join("done").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_keeps_running() {
    let shell = shell().await;
    let pid = shell.dir.path().join("pid");
    // The shell ends, but something in the background still holds the pipe.
    let start = Instant::now();
    let (output, _) = shell.command("sleep 60 & echo $! > pid; echo hi").await;
    assert_eq!(output, ToolOutput::ok("hi\n"));
    until_dead(&pid).await;

    // The time is over.
    let arguments = json!({"command": "echo hi; sleep 60 & echo $! > pid; wait", "timeout": 1});
    let (output, _) = shell.run(arguments).await;
    assert_eq!(output, ToolOutput::error("hi\n[stopped after 1 seconds]"));
    until_dead(&pid).await;

    // The call is cancelled.
    std::fs::remove_file(&pid).unwrap();
    let call = shell.command("sleep 60 & echo $! > pid; wait");
    let started = async {
        while std::fs::read_to_string(&pid).unwrap_or_default().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        _ = call => panic!("the command goes on"),
        () = started => {}
    }
    until_dead(&pid).await;
    assert!(start.elapsed() < Duration::from_secs(40));
}
