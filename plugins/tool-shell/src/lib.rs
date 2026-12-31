//! A tool that runs shell commands, in the foreground and, when the profile allows it,
//! in the background.
//!
//! mh cannot know what a command does, so each call needs an approval. The background
//! tools are off unless `[plugin.tool-shell] background = true`, and `mh run` never
//! offers them.

mod command;
mod jobs;

use std::path::PathBuf;
use std::sync::Arc;

use contract_tools::{
    DEFAULT_JOB_TIMEOUT, Effect, JobError, JobId, JobInfo, JobState, JobsWatch, MAX_JOB_READ,
    MAX_JOB_TIMEOUT, SessionDeleted, ShellJobs, ShellLaunch, ToolCall, ToolCx, ToolDef, ToolOutput,
    ToolRegistry,
};
use mh_core::{Context, HandlerOpts, Manifest, Plugin, async_trait};
use mh_profile::{ConfigError, PluginConfig};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::command::{DEFAULT_TIMEOUT, MAX_TIMEOUT};
use crate::jobs::Jobs;

pub use crate::jobs::StartError;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    /// Offers `shell_start`, `shell_jobs`, `shell_read` and `shell_stop`. Off by default.
    #[serde(default)]
    background: bool,
}

#[derive(Default)]
pub struct ToolShell {
    activity: Arc<tokio::sync::RwLock<()>>,
    data_dir: Option<PathBuf>,
    background: bool,
}

impl ToolShell {
    /// A running operation holds a read lease until it has ended.
    pub fn idle(&self) -> Option<tokio::sync::OwnedRwLockWriteGuard<()>> {
        self.activity.clone().try_write_owned().ok()
    }

    /// `data_dir` keeps the small record that lets a failed start be marked unknown
    /// after a restart. Without one nothing is written.
    pub fn new(data_dir: impl Into<Option<PathBuf>>) -> Self {
        Self {
            data_dir: data_dir.into(),
            background: false,
            activity: Arc::default(),
        }
    }

    /// Without the approval of the profile. Mostly for tests.
    pub fn with_background(mut self, background: bool) -> Self {
        self.background = background;
        self
    }

    /// Takes `[plugin.tool-shell]` of the profile.
    pub fn with_settings(mut self, config: &PluginConfig<'_>) -> Result<Self, ConfigError> {
        let settings: Settings = config.parse()?;
        self.background = settings.background;
        Ok(self)
    }
}

#[async_trait]
impl Plugin for ToolShell {
    fn manifest(&self) -> Manifest {
        Manifest::new("tool-shell")
            .requires::<dyn ToolRegistry>()
            .provides::<dyn ShellJobs>()
    }

    async fn apply(&self, ctx: Context) -> anyhow::Result<()> {
        let jobs = Jobs::new(
            self.background,
            self.data_dir.clone(),
            self.activity.clone(),
        );
        let registry = ctx.require::<dyn ToolRegistry>()?;

        let launch_ctx = ctx.clone();
        let shell_ctx = ctx.clone();
        let shell = ToolDef {
            name: "shell".to_string(),
            description: "Runs a command with `/bin/sh -c` in the working directory. Returns \
                          stdout and stderr together. There is no input. Processes that still \
                          run when the shell ends are stopped. The command ends with the turn."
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
                let launch_ctx = shell_ctx.clone();
                async move {
                    let args: Args = match parse(&call.arguments) {
                        Ok(args) => args,
                        Err(e) => return wrong(e),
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
        registry.register(&ctx, shell)?;

        if jobs.is_enabled() {
            register_background(&ctx, &registry, &jobs, &launch_ctx)?;
        }

        // Deleting a session stops its commands and waits until they are gone.
        let for_delete = jobs.clone();
        let opts = HandlerOpts {
            priority: 0,
            // Waiting for the kill and the reap is part of the delete.
            timeout: None,
        };
        ctx.on_with::<SessionDeleted>(opts, move |event: Arc<SessionDeleted>| {
            let jobs = for_delete.clone();
            async move {
                jobs.stop_session(&event.session).await;
                Ok(())
            }
        })?;

        // Unloading the plugin and a normal shutdown stop everything that still runs.
        let for_shutdown = jobs.clone();
        ctx.effect(async move { for_shutdown.shutdown().await })?;
        let service: Arc<dyn ShellJobs> = Arc::new(jobs);
        let for_question = service.clone();
        ctx.on::<JobsWatch>(move |question: Arc<JobsWatch>| {
            let _ = question.answer.send(for_question.clone());
            async { Ok(()) }
        })?;
        ctx.provide::<dyn ShellJobs>(service)?;
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    command: String,
    /// In seconds.
    timeout: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartArgs {
    command: String,
    /// In seconds.
    timeout: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    id: String,
    cursor: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StopArgs {
    id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

fn parse<T: serde::de::DeserializeOwned>(arguments: &Value) -> Result<T, String> {
    serde_json::from_value(arguments.clone()).map_err(|e| format!("the arguments are wrong: {e}"))
}

fn no_args(arguments: &Value) -> Result<NoArgs, String> {
    match arguments {
        Value::Null => Ok(NoArgs {}),
        value => parse(value),
    }
}

fn wrong(error: String) -> ToolOutput {
    ToolOutput::error(error)
}

fn register_background(
    ctx: &Context,
    registry: &Arc<dyn ToolRegistry>,
    jobs: &Jobs,
    launch_ctx: &Context,
) -> anyhow::Result<()> {
    let start_ctx = launch_ctx.clone();
    let start_jobs = jobs.clone();
    let start = ToolDef {
        name: "shell_start".to_string(),
        description: format!(
            "Starts a command with `/bin/sh -c` in the background, in the working directory \
             of the session and in a process group of its own. Returns at once with the job \
             id and its state; it does not wait until a server is ready. Use `shell_read` \
             with the id and a cursor to read the output, `shell_jobs` to find the job \
             again, and `shell_stop` to stop it. The command is stopped after `timeout` \
             seconds, {DEFAULT_JOB_TIMEOUT} by default and at most {MAX_JOB_TIMEOUT}. The \
             end of the turn does not stop it; deleting the session does."
        ),
        parameters: json!({
            "type": "object",
            "properties": {
                "command": {"type": "string"},
                "timeout": {
                    "type": "integer", "minimum": 1, "maximum": MAX_JOB_TIMEOUT,
                    "description": format!("The most seconds that the command can take. The default is {DEFAULT_JOB_TIMEOUT}."),
                },
            },
            "required": ["command"],
            "additionalProperties": false,
        }),
        effect: Effect::Any,
        concurrent: false,
        run: ctx.callback(move |(call, cx): (ToolCall, ToolCx)| {
            let (launch_ctx, jobs) = (start_ctx.clone(), start_jobs.clone());
            async move {
                let args: StartArgs = match parse(&call.arguments) {
                    Ok(args) => args,
                    Err(e) => return wrong(e),
                };
                let timeout = args
                    .timeout
                    .unwrap_or(DEFAULT_JOB_TIMEOUT)
                    .clamp(1, MAX_JOB_TIMEOUT);
                let launch = match launch_ctx.emit(ShellLaunch::default()).await {
                    Ok(launch) => launch,
                    Err(e) => return ToolOutput::error(format!("cannot prepare the shell: {e}")),
                };
                let started = jobs
                    .start(
                        cx.session.clone(),
                        args.command,
                        cx.cwd.clone(),
                        timeout,
                        launch.wrapper.as_ref(),
                    )
                    .await;
                match started {
                    Ok(info) => match info.end {
                        None => ToolOutput::ok(format!("job {}: {}", info.id, info.state_text())),
                        Some(_) => {
                            ToolOutput::error(format!("job {}: {}", info.id, info.state_text()))
                        }
                    },
                    Err(error) => wrong(error.to_string()),
                }
            }
        }),
    };
    registry.register(ctx, start)?;

    let list_jobs = jobs.clone();
    let list = ToolDef {
        name: "shell_jobs".to_string(),
        description: "Lists the background commands of this session: their ids, commands, \
                      working directories, states and deadlines. Use it to find a job again \
                      after the conversation was compacted."
            .to_string(),
        parameters: json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false,
        }),
        effect: Effect::None,
        concurrent: false,
        run: ctx.callback(move |(call, cx): (ToolCall, ToolCx)| {
            let jobs = list_jobs.clone();
            async move {
                if let Err(e) = no_args(&call.arguments) {
                    return wrong(e);
                }
                let listed = match jobs.list(cx.session.clone()).await {
                    Ok(listed) => listed,
                    Err(error) => return job_error(error),
                };
                if listed.is_empty() {
                    return ToolOutput::ok("No background commands in this session.");
                }
                let lines: Vec<String> = listed.iter().map(describe_job).collect();
                ToolOutput::ok(lines.join("\n"))
            }
        }),
    };
    registry.register(ctx, list)?;

    let read_jobs = jobs.clone();
    let read = ToolDef {
        name: "shell_read".to_string(),
        description: format!(
            "Reads the output of a background command of this session from `cursor` (0 by \
             default). Returns at most {MAX_JOB_READ} bytes, the next cursor, a note when \
             older output was dropped, and how the command ended when it has. Only the last \
             {MAX_JOB_OUTPUT_HINT} of the output are kept.",
            MAX_JOB_OUTPUT_HINT = "1 MiB",
        ),
        parameters: json!({
            "type": "object",
            "properties": {
                "id": {"type": "string", "description": "The id of the job."},
                "cursor": {"type": "integer", "minimum": 0, "description": "The byte to read from. The default is 0."},
            },
            "required": ["id"],
            "additionalProperties": false,
        }),
        effect: Effect::None,
        concurrent: false,
        run: ctx.callback(move |(call, cx): (ToolCall, ToolCx)| {
            let jobs = read_jobs.clone();
            async move {
                let args: ReadArgs = match parse(&call.arguments) {
                    Ok(args) => args,
                    Err(e) => return wrong(e),
                };
                let id = JobId::new(args.id);
                let read = match jobs
                    .read(cx.session.clone(), id.clone(), args.cursor.unwrap_or(0))
                    .await
                {
                    Ok(read) => read,
                    Err(error) => return job_error(error),
                };
                ToolOutput::ok(describe_read(&id, &read))
            }
        }),
    };
    registry.register(ctx, read)?;

    let stop_jobs = jobs.clone();
    let stop = ToolDef {
        name: "shell_stop".to_string(),
        description: "Stops a background command of this session and waits until it is \
                      gone. A command that already ended stays as it ended. Stopping it \
                      again gives the same state."
            .to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "id": {"type": "string", "description": "The id of the job."},
            },
            "required": ["id"],
            "additionalProperties": false,
        }),
        effect: Effect::Any,
        concurrent: false,
        run: ctx.callback(move |(call, cx): (ToolCall, ToolCx)| {
            let jobs = stop_jobs.clone();
            async move {
                let args: StopArgs = match parse(&call.arguments) {
                    Ok(args) => args,
                    Err(e) => return wrong(e),
                };
                match jobs.stop(cx.session.clone(), JobId::new(args.id)).await {
                    Ok(info) => ToolOutput::ok(format!("job {}: {}", info.id, info.state_text())),
                    Err(error) => job_error(error),
                }
            }
        }),
    };
    registry.register(ctx, stop)?;
    Ok(())
}

fn job_error(error: JobError) -> ToolOutput {
    match error {
        JobError::NotFound => {
            ToolOutput::error("this session has no background command with this id")
        }
        error => ToolOutput::error(format!(
            "cannot do that with the background command: {error}"
        )),
    }
}

fn describe_job(info: &JobInfo) -> String {
    let command = info.command.replace(['\n', '\r'], " ");
    format!(
        "job {}: {}; {}s deadline; {} bytes; in {}: {command}",
        info.id,
        info.state_text(),
        info.timeout,
        info.output,
        info.cwd.display()
    )
}

fn describe_read(id: &JobId, read: &contract_tools::JobRead) -> String {
    let mut text = String::new();
    if read.dropped > 0 {
        text.push_str(&format!(
            "[{} bytes before this point were dropped]\n",
            read.dropped
        ));
    }
    text.push_str(&read.text);
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    let state = read.state_text();
    match read.state {
        JobState::Starting | JobState::Running => {
            text.push_str(&format!("[job {id}: {state}; next cursor {}", read.next));
        }
        JobState::Ended => {
            text.push_str(&format!(
                "[job {id}: {state}; {} bytes in all; next cursor {}",
                read.total, read.next
            ));
        }
    }
    if read.more {
        text.push_str("; more output follows");
    }
    text.push(']');
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_settings_are_refused() {
        PluginConfig::assert_no_unknown_fields::<Settings>("background = true");
    }
}
