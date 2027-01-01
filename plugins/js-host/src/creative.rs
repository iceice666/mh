//! The creative agent and its direct tools. A slot serializes edits from all sessions
//! with edits from the file watcher, including while a tool call is cancelled.

use std::sync::Arc;

use contract_agent::{AgentDef, AgentId};
use contract_tools::{
    CREATIVE, Effect, ToolCall, ToolCx, ToolDef, ToolFilter, ToolOutput, is_plugin_change,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::slot::{Command, Slots};
use crate::{Permissions, Shared};

const PROMPT: &str = "\
You develop mh plugins with the user. Start with a small, working in-memory prototype, \
not a project edit. Use plugin_list and plugin_read before revising existing work. Use \
plugin_load for a complete single module, test the resulting tool or UI, check plugin_logs, \
and iterate under the same name. Explain how to try it and what you actually tested. \
Temporary plugins run across sessions until unloaded or mh stops. Call plugin_permissions \
with the plugin name to check the profile ceiling. Request only needed permissions, and \
supply the SAME permissions object in manifest and plugin_load. Describe sensitive behavior \
before requesting approval. Use ctx.secrets.request(alias) for authenticated JSON. \
Never ask for, extract, log, embed or return credentials, or use shell, files, other agents \
or tools to retrieve them or grant permissions. If access is missing, explain what the user \
needs to configure in the host profile and stop. Do not modify the policy yourself. \
The user sets [plugin.js-host] drafts = ['demo'], [plugin.js-host.grants.demo] \
secrets = ['usage'], and [plugin.js-host.secrets.usage] with url (a fixed trusted HTTPS \
GET endpoint returning JSON), env (variable name) or key_file (basename in keys/), and \
auth ('bearer' by default, 'x-api-key' or 'x-auth-token'). Plain fetch requires a separate \
network grant for its exact origin. Never suggest sending credentials to an unverified URL. \
Never bypass approvals. Only use plugin_save when the user wants persistence: the saved \
plugin is trusted code that starts automatically. Only port a validated plugin to a native \
Rust crate when requested. Inspect the repository first, write tests (use default to run commands), \
and avoid registering two copies. Paths are relative to the working directory.\n\n\
Use the following mh API. Only import from 'mh'. Export const manifest = { name: 'demo', \
api: 1, requires: ['ui.registry'] }; export default function apply(ctx) { \
ctx.require('ui.registry').addStatusItem({ text: 'Hello' }); }. Temporary plugins cannot \
approve calls. Use console.log to debug.\n";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Load {
    name: String,
    code: String,
    language: Option<String>,
    #[serde(default)]
    permissions: Permissions,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Named {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    name: String,
    revision: String,
}

pub fn register(shared: &Shared, slots: Arc<Slots>) -> anyhow::Result<()> {
    shared.agents.register(
        &shared.ctx,
        AgentDef {
            id: AgentId::new(CREATIVE),
            description: "Builds and tests JavaScript and TypeScript plugins.".into(),
            system_prompt: format!("{PROMPT}{}", include_str!("../../../js/types/index.d.ts")),
            model: None,
            tools: ToolFilter::All,
        },
    )?;
    let name =
        json!({"type":"string", "description":"Plugin directory name or temporary manifest name."});
    let named = json!({"name":name});
    let change = json!({"name":name, "revision":{"type":"string", "description":"Current revision from plugin_list or plugin_load."}});
    let list = json!({"type":"array", "items":{"type":"string"}});
    let load = json!({
        "permissions": {
            "type":"object", "description":"Must match manifest.permissions. Omit for no permissions.",
            "properties": {"network":list, "tools":list, "secrets":list, "events":list},
            "additionalProperties":false
        },
        "name": {"type":"string", "description":"Use a short ASCII name with letters, digits, hyphens or underscores. Must match manifest.name."},
        "code": {"type":"string", "description":"Complete module exporting manifest and default apply(ctx)."},
        "language": {"type":"string", "enum":["ts","js"], "description":"Defaults to ts."}
    });
    let tools = [
        (
            "plugin_list",
            "Lists temporary and installed mh plugins, their status and revisions.",
            json!({}),
            vec![],
        ),
        (
            "plugin_load",
            "Runs or replaces one temporary plugin across all sessions. Requires approval. Does not write a file.",
            load,
            vec!["name", "code"],
        ),
        (
            "plugin_permissions",
            "Shows the permissions allowed by the host for this draft and installed plugin. No credentials or URLs of secret endpoints.",
            named.clone(),
            vec!["name"],
        ),
        (
            "plugin_read",
            "Returns the original entry module of a loaded plugin.",
            named.clone(),
            vec!["name"],
        ),
        (
            "plugin_logs",
            "Shows recent console messages and load errors for a plugin.",
            named,
            vec!["name"],
        ),
        (
            "plugin_unload",
            "Removes a temporary plugin and its registrations. Requires approval.",
            change.clone(),
            vec!["name", "revision"],
        ),
        (
            "plugin_save",
            "Installs this temporary revision as a trusted, automatically loaded plugin. Requires approval. Never overwrites an existing directory.",
            change,
            vec!["name", "revision"],
        ),
    ];
    for (name, description, properties, required) in tools {
        let slots = slots.clone();
        let run = shared.ctx.callback(move |(call, _): (ToolCall, ToolCx)| {
            let slots = slots.clone();
            async move {
                match dispatch(&slots, name, call.arguments).await {
                    Ok(result) => ToolOutput::ok(result.to_string()),
                    Err(error) => ToolOutput::error(error.to_string()),
                }
            }
        });
        let parameters = json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        });
        shared.tools.register(
            &shared.ctx,
            ToolDef {
                name: name.into(),
                description: description.into(),
                parameters,
                effect: if is_plugin_change(name) {
                    Effect::Any
                } else {
                    Effect::None
                },
                concurrent: false,
                run,
            },
        )?;
    }
    Ok(())
}

async fn dispatch(slots: &Slots, tool: &str, args: Value) -> anyhow::Result<Value> {
    let (name, command) = match tool {
        "plugin_list" => return slots.list().await,
        "plugin_permissions" => {
            let Named { name } = serde_json::from_value(args)?;
            return Ok(slots.permissions(&name));
        }
        "plugin_load" => {
            let Load {
                name,
                code,
                language,
                permissions,
            } = serde_json::from_value(args)?;
            anyhow::ensure!(
                !name.is_empty()
                    && name.len() <= 80
                    && name != "node_modules"
                    && name
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
                "invalid temporary plugin name"
            );
            anyhow::ensure!(code.len() <= 512 * 1024, "plugin source exceeds 512 KiB");
            let entry = match language.as_deref() {
                Some("ts") | None => "index.ts",
                Some("js") => "index.js",
                _ => anyhow::bail!("language must be ts or js"),
            };
            (
                name,
                Command::Load {
                    entry,
                    code,
                    permissions,
                },
            )
        }
        "plugin_save" | "plugin_unload" => {
            let Change { name, revision } = serde_json::from_value(args)?;
            let command = if tool == "plugin_save" {
                Command::Save(revision)
            } else {
                Command::Unload(revision)
            };
            (name, command)
        }
        _ => {
            let Named { name } = serde_json::from_value(args)?;
            let command = if tool == "plugin_read" {
                Command::Read
            } else {
                Command::Logs
            };
            (name, command)
        }
    };
    slots.request(&name, command).await
}
