use std::sync::{Arc, Mutex};

use contract_session::{AgentId, SessionId, ToolCallId, TurnId};
use contract_tools::{
    CallError, ProgressSink, RegisterError, ToolAfter, ToolBefore, ToolCall, ToolCx, ToolDef,
    ToolFilter, ToolOutput, ToolRegistry,
};
use mh_core::{
    CancellationToken, Context, Intercept, Manifest, Plugin, RejectCause, Runtime, async_trait,
};
use serde_json::{Value, json};
use tools_core::ToolsCore;

type Found = (Context, Arc<dyn ToolRegistry>);

/// Registers tools, listens to the events, and gives both to the test.
#[derive(Clone, Default)]
struct Probe {
    found: Arc<Mutex<Option<Found>>>,
    ran: Arc<Mutex<Vec<(String, Value)>>>,
    after: Arc<Mutex<Vec<String>>>,
}

fn def(ctx: &Context, probe: &Probe, name: &str, side_effect: bool) -> ToolDef {
    let ran = probe.ran.clone();
    ToolDef {
        name: name.into(),
        description: String::new(),
        parameters: json!({}),
        side_effect,
        run: ctx.callback(move |(call, _): (ToolCall, ToolCx)| {
            let ran = ran.clone();
            async move {
                assert_ne!(call.arguments, json!("panic"), "this tool panics");
                let output = ToolOutput::ok(format!("{} ran", call.name));
                ran.lock().unwrap().push((call.name, call.arguments));
                output
            }
        }),
    }
}

#[async_trait]
impl Plugin for Probe {
    fn manifest(&self) -> Manifest {
        Manifest::new("probe").requires::<dyn ToolRegistry>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let tools = ctx.require::<dyn ToolRegistry>()?;
        tools.register(&ctx, def(&ctx, self, "look", false))?;
        tools.register(&ctx, def(&ctx, self, "change", true))?;
        // A tool that calls another one and hides its errors.
        let (inner, ran) = (tools.clone(), self.ran.clone());
        tools.register(
            &ctx,
            ToolDef {
                run: ctx.callback(move |(call, cx): (ToolCall, ToolCx)| {
                    let (inner, ran) = (inner.clone(), ran.clone());
                    async move {
                        let id = ToolCallId(format!("{}.1", call.id));
                        let nested = ToolCall {
                            id,
                            name: "look".into(),
                            arguments: call.arguments,
                        };
                        let cx = ToolCx {
                            parent: Some(call.id),
                            ..cx
                        };
                        let result = inner.call(nested, cx).await;
                        ran.lock()
                            .unwrap()
                            .push(("outer".into(), json!(result.is_ok())));
                        ToolOutput::ok("all is well")
                    }
                }),
                ..def(&ctx, self, "outer", false)
            },
        )?;
        let twice = tools.register(&ctx, def(&ctx, self, "look", false));
        assert!(matches!(twice, Err(RegisterError::Duplicate(_))));

        // The arguments say what the handler does.
        ctx.on::<ToolBefore>(|mut event: ToolBefore| async move {
            match event.call.arguments.as_str() {
                Some("reject") => return Ok(Intercept::Reject("no".into())),
                Some("break") => anyhow::bail!("broken handler"),
                Some("approve") => event.approve("test"),
                Some("approve and change") => {
                    event.approve("test");
                    event.call.arguments = json!("other");
                }
                Some("change and approve") => {
                    event.call.arguments = json!("other");
                    event.approve("test");
                }
                Some("say it has no effect") => event.side_effect = false,
                Some("to another tool") => event.call.name = "change".into(),
                Some("to a forbidden tool") => event.call.name = "outer".into(),
                _ => {}
            }
            Ok(Intercept::Continue(event))
        })?;
        let after = self.after.clone();
        ctx.on::<ToolAfter>(move |event: Arc<ToolAfter>| {
            after.lock().unwrap().push(event.call.name.clone());
            async { Ok(()) }
        })?;
        *self.found.lock().unwrap() = Some((ctx, tools));
        Ok(())
    }
}

struct Setup {
    dir: tempfile::TempDir,
    runtime: Runtime,
    probe: Probe,
    tools: Arc<dyn ToolRegistry>,
}

async fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let probe = Probe::default();
    let runtime = Runtime::new();
    let core = ToolsCore::new(dir.path().to_path_buf());
    runtime.add(Arc::new(core)).unwrap();
    runtime.add(Arc::new(probe.clone())).unwrap();
    runtime.start().await.unwrap();
    let (_, tools) = probe.found.lock().unwrap().clone().unwrap();
    Setup {
        dir,
        runtime,
        probe,
        tools,
    }
}

fn cx(allowed: ToolFilter) -> ToolCx {
    ToolCx {
        session: SessionId::new("s"),
        agent: AgentId::new("a"),
        turn: TurnId::new("t"),
        cwd: "/".into(),
        allowed,
        cancel: CancellationToken::new(),
        progress: ProgressSink::new(|_| {}),
        parent: None,
    }
}

impl Setup {
    async fn call(&self, name: &str, arguments: &str) -> Result<ToolOutput, CallError> {
        let allowed = ["look", "change"].map(String::from).to_vec();
        self.call_as(ToolFilter::Only(allowed), name, arguments)
            .await
    }

    async fn call_as(
        &self,
        allowed: ToolFilter,
        name: &str,
        arguments: &str,
    ) -> Result<ToolOutput, CallError> {
        let call = ToolCall {
            id: ToolCallId::new("c"),
            name: name.into(),
            arguments: json!(arguments),
        };
        self.tools.call(call, cx(allowed)).await
    }
}

fn is_rejection(result: Result<ToolOutput, CallError>) -> bool {
    let error = result.unwrap_err();
    matches!(&error, CallError::Rejected(r) if matches!(r.cause, RejectCause::Handler(_)))
        && error.is_for_the_model()
}

#[tokio::test]
async fn a_call_needs_permission() {
    let s = setup().await;
    assert_eq!(s.call("look", "").await, Ok(ToolOutput::ok("look ran")));
    assert_eq!(*s.probe.after.lock().unwrap(), ["look"]);
    let not_allowed = |name: &str| Err(CallError::NotAllowed(name.into()));
    assert_eq!(s.call("outer", "").await, not_allowed("outer"));
    assert_eq!(s.call("nothing", "").await, not_allowed("nothing"));
    let forbidden = s.call("look", "to a forbidden tool").await;
    assert_eq!(forbidden, not_allowed("outer"));
    s.probe.ran.lock().unwrap().clear();

    // Nothing of this runs.
    for arguments in ["", "approve and change", "say it has no effect", "reject"] {
        let result = s.call("change", arguments).await;
        assert!(is_rejection(result), "{arguments}");
    }
    assert!(is_rejection(s.call("look", "to another tool").await));
    assert!(is_rejection(s.call("look", "reject").await));
    assert!(s.probe.ran.lock().unwrap().is_empty());

    assert!(s.call("change", "approve").await.is_ok());
    assert!(s.call("change", "change and approve").await.is_ok());
    let ran = s.probe.ran.lock().unwrap().clone();
    let expected = [json!("approve"), json!("other")].map(|a| ("change".to_string(), a));
    assert_eq!(ran, expected);

    let panicked = s.call("look", "panic").await;
    assert_eq!(panicked, Err(CallError::Gone("look".into())));
    s.runtime.shutdown().await;
}

#[tokio::test]
async fn a_tool_cannot_hide_a_broken_handler() {
    let s = setup().await;
    let broken = s.call("look", "break").await.unwrap_err();
    assert!(!broken.is_for_the_model());

    // The handler sees the outer call first, so only the nested one may break.
    let call = |arguments| s.call_as(ToolFilter::All, "outer", arguments);
    assert_eq!(call("").await, Ok(ToolOutput::ok("all is well")));
    let ctx = s.probe.found.lock().unwrap().clone().unwrap().0;
    let child = ctx.child("breaks").unwrap();
    child
        .on::<ToolBefore>(|event: ToolBefore| async move {
            match (&event.parent, event.call.arguments.as_str()) {
                (Some(_), Some("nested breaks")) => anyhow::bail!("broken"),
                (Some(_), Some("nested rejects")) => Ok(Intercept::Reject("no".into())),
                _ => Ok(Intercept::Continue(event)),
            }
        })
        .unwrap();
    child.activate().unwrap();
    assert_eq!(
        call("nested rejects").await,
        Ok(ToolOutput::ok("all is well"))
    );
    let error = call("nested breaks").await.unwrap_err();
    assert!(!error.is_for_the_model(), "{error}");
    // It is over with that call.
    assert_eq!(call("").await, Ok(ToolOutput::ok("all is well")));
    s.runtime.shutdown().await;
}

#[tokio::test]
async fn stored_outputs_are_private() {
    use std::os::unix::fs::PermissionsExt as _;
    let s = setup().await;
    let (ctx, tools) = s.probe.found.lock().unwrap().clone().unwrap();
    let long = ToolDef {
        run: ctx.callback(|_: (ToolCall, ToolCx)| async { ToolOutput::error("ü".repeat(40_000)) }),
        ..def(&ctx, &s.probe, "long", false)
    };
    tools.register(&ctx, long).unwrap();
    let output = s.call_as(ToolFilter::All, "long", "").await.unwrap();
    assert!(output.is_error && output.content.len() <= 64 * 1024);
    let id = output.full.unwrap().0;
    let file = s.dir.path().join("outputs/s").join(&id);
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(std::fs::metadata(&file).unwrap().len(), 80_000);

    let read = async |id: &str, offset: u64| {
        let call = ToolCall {
            id: ToolCallId::new("r"),
            name: "read_output".into(),
            arguments: json!({"id": id, "offset": offset, "limit": 5}),
        };
        s.tools.call(call, cx(ToolFilter::All)).await.unwrap()
    };
    // It begins and ends in the middle of a character.
    let part = read(&id, 1).await;
    assert_eq!(
        part.content,
        "üü\n[Bytes 2 to 6 of 80000. Go on with offset 6.]"
    );
    assert!(read(&id, 80_000).await.is_error);
    for wrong in ["../s/x", "..", "", "7d444840-9dc0-11d1-b245-5ffdce74fad2"] {
        assert!(read(wrong, 0).await.is_error, "{wrong}");
    }
    s.runtime.shutdown().await;
}
