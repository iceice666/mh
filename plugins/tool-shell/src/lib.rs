//! A tool that runs shell commands.
//!
//! mh cannot know what a command does, so each call needs an approval.

mod command;

use contract_tools::{Effect, ShellLaunch, ToolCall, ToolCx, ToolDef, ToolOutput, ToolRegistry};
use mh_core::{Context, Manifest, Plugin, async_trait};
use serde::Deserialize;
use serde_json::json;

use crate::command::{DEFAULT_TIMEOUT, MAX_TIMEOUT};

pub struct ToolShell;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    command: String,
    /// In seconds.
    timeout: Option<u64>,
}

#[async_trait]
impl Plugin for ToolShell {
    fn manifest(&self) -> Manifest {
        Manifest::new("tool-shell").requires::<dyn ToolRegistry>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let launch_ctx = ctx.clone();
        let tool = ToolDef {
            name: "shell".to_string(),
            description: "Runs a command with `/bin/sh -c` in the working directory. Returns \
                          stdout and stderr together. There is no input. Processes that still \
                          run when the shell ends are stopped."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string"},
                    "timeout": {
                        "type": "integer", "minimum": 1, "maximum": MAX_TIMEOUT,
                        "description": format!("The most seconds that the command can take. The default is {DEFAULT_TIMEOUT}."),
                    },
                },
                "required": ["command"],
                "additionalProperties": false,
            }),
            effect: Effect::Any,
            concurrent: false,
            run: ctx.callback(move |(call, cx): (ToolCall, ToolCx)| {
                let launch_ctx = launch_ctx.clone();
                async move {
                    let args: Args = match serde_json::from_value(call.arguments) {
                        Ok(args) => args,
                        Err(e) => {
                            return ToolOutput::error(format!("the arguments are wrong: {e}"));
                        }
                    };
                    let timeout = args
                        .timeout
                        .unwrap_or(DEFAULT_TIMEOUT)
                        .clamp(1, MAX_TIMEOUT);
                    let launch = match launch_ctx.emit(ShellLaunch::default()).await {
                        Ok(launch) => launch,
                        Err(e) => {
                            return ToolOutput::error(format!("cannot prepare the shell: {e}"));
                        }
                    };
                    command::run(&args.command, timeout, &cx, launch.wrapper.as_ref())
                        .await
                        .unwrap_or_else(|e| {
                            ToolOutput::error(format!("cannot run the command: {e}"))
                        })
                }
            }),
        };
        ctx.require::<dyn ToolRegistry>()?.register(&ctx, tool)?;
        Ok(())
    }
}
