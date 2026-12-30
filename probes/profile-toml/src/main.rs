//! Probe for step 2a: can a profile error name the file and the line when the
//! plugins define their own settings types, and when a user file is laid over
//! a built-in profile?
//!
//!   cargo run --manifest-path probes/profile-toml/Cargo.toml
//!
//! Each case marks the line where the mistake is with `# <-- here`. A case
//! passes when the reported file and line are the marked ones.

mod profile;

use std::collections::BTreeMap;
use std::fmt::Debug;

use profile::{Diag, PluginConfig, Sources};
use serde::Deserialize;
use serde::de::DeserializeOwned;

/// A path in a settings file. `~/` is replaced when the value is read.
#[derive(Debug, PartialEq)]
pub struct ConfigPath(String);

impl<'de> Deserialize<'de> for ConfigPath {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Ok(ConfigPath(match raw.strip_prefix("~/") {
            Some(rest) => format!("/home/user/{rest}"),
            None => raw,
        }))
    }
}

/// The settings types of the plugins, written twice: once with
/// `deny_unknown_fields` on every struct and once without.
macro_rules! settings_types {
    ($($deny:meta)?) => {
        use super::ConfigPath;
        use serde::Deserialize;
        use std::collections::BTreeMap;

        #[derive(Debug, Deserialize)]
        $(#[$deny])?
        pub struct JsHost {
            pub memory_limit_mb: u64,
            #[serde(default)]
            pub cpu_timeout_ms: u64,
            #[serde(default)]
            pub await_timeout_ms: u64,
        }

        #[derive(Debug, Deserialize, PartialEq)]
        #[serde(rename_all = "kebab-case")]
        pub enum AuthMethod {
            Siwc,
            ApiKey,
        }

        #[derive(Debug, Deserialize)]
        $(#[$deny])?
        pub struct LlmCore {
            pub providers: Vec<String>,
            pub default_model: String,
            #[serde(default)]
            pub auth: BTreeMap<String, AuthMethod>,
        }

        #[derive(Debug, Deserialize)]
        $(#[$deny])?
        pub struct Tls {
            pub cert: ConfigPath,
            pub key: ConfigPath,
        }

        #[derive(Debug, Deserialize)]
        $(#[$deny])?
        pub struct Listen {
            pub addr: std::net::SocketAddr,
            #[serde(default)]
            pub tls: bool,
        }

        #[derive(Debug, Deserialize)]
        $(#[$deny])?
        pub struct RpcServer {
            pub bind: std::net::SocketAddr,
            pub token_file: ConfigPath,
            pub export: Vec<String>,
            #[serde(default)]
            pub allow_remote_credential_import: bool,
            pub tls: Option<Tls>,
            #[serde(default)]
            pub listen: Vec<Listen>,
        }

        #[derive(Debug, Deserialize)]
        $(#[$deny])?
        pub struct RpcClient {
            pub url: String,
            pub token_file: ConfigPath,
        }

        /// An enum that serde reads through a buffer.
        #[derive(Debug, Deserialize)]
        #[serde(tag = "kind", rename_all = "kebab-case")]
        $(#[$deny])?
        pub enum Secrets {
            File { path: ConfigPath },
            Env { var: String },
        }

        #[derive(Debug, Deserialize)]
        pub struct Limits {
            pub memory_limit_mb: u64,
        }

        /// A struct with `flatten`, which serde also reads through a buffer.
        /// serde does not accept `deny_unknown_fields` next to `flatten`.
        #[derive(Debug, Deserialize)]
        pub struct Flat {
            pub name: String,
            #[serde(flatten)]
            pub limits: Limits,
        }
    };
}

// The fields are only printed.
#[allow(dead_code)]
mod strict {
    settings_types!(serde(deny_unknown_fields));
}

#[allow(dead_code)]
mod lax {
    settings_types!();
}

/// A test that the author of a plugin can run on a settings type: put a key
/// that the type does not have into every table of a valid sample, and see
/// that each of them is refused. Returns the tables that took the key.
fn tables_that_accept_unknown_keys<T: DeserializeOwned>(sample: &str, way: Way) -> Vec<String> {
    let mut sources = Sources::new();
    let index = sources.add("sample.toml", sample);
    let valid = PluginConfig::whole_file(&sources, index).expect("the sample parses");
    let parse = |config: &PluginConfig<'_>| match way {
        Way::Deny => config.parse::<T>().is_ok(),
        Way::Unread => config.parse_and_report_unread::<T>().is_ok(),
    };
    assert!(parse(&valid), "the sample is valid for the type");
    valid
        .with_an_unknown_key_in_each_table()
        .into_iter()
        .filter(|(_, c)| parse(c))
        .map(|(path, _)| path)
        .collect()
}

const KNOWN: &[&str] = &[
    "llm-core",
    "js-host",
    "rpc-server",
    "rpc-client",
    "secrets",
    "flat",
];

#[derive(Clone, Copy, PartialEq)]
enum Way {
    /// `deny_unknown_fields` on the types.
    Deny,
    /// `serde_ignored` around the types.
    Unread,
}

fn construct(name: &str, config: &PluginConfig<'_>, way: Way) -> Result<String, Vec<Diag>> {
    fn go<S: DeserializeOwned + Debug, L: DeserializeOwned + Debug>(
        config: &PluginConfig<'_>,
        way: Way,
    ) -> Result<String, Vec<Diag>> {
        match way {
            Way::Deny => config.parse::<S>().map(|v| format!("{v:?}")),
            Way::Unread => config
                .parse_and_report_unread::<L>()
                .map(|v| format!("{v:?}")),
        }
    }
    match name {
        "llm-core" => go::<strict::LlmCore, lax::LlmCore>(config, way),
        "js-host" => go::<strict::JsHost, lax::JsHost>(config, way),
        "rpc-server" => go::<strict::RpcServer, lax::RpcServer>(config, way),
        "rpc-client" => go::<strict::RpcClient, lax::RpcClient>(config, way),
        "secrets" => go::<strict::Secrets, lax::Secrets>(config, way),
        "flat" => go::<strict::Flat, lax::Flat>(config, way),
        other => unreachable!("{other} is in KNOWN"),
    }
}

const SERVER: &str = r#"[profile]
plugins = ["llm-core", "js-host", "rpc-server", "secrets"]

[plugin.llm-core]
providers = ["openai", "anthropic"]
default_model = "openai/some-model"

[plugin.llm-core.auth]
openai = "siwc"
anthropic = "api-key"

[plugin.js-host]
memory_limit_mb = 64
cpu_timeout_ms = 1000
await_timeout_ms = 30000

[plugin.rpc-server]
bind = "127.0.0.1:7400"
token_file = "~/.config/mh/token"
export = ["agent.service"]

[plugin.secrets]
kind = "env"
var = "MH_KEY"
"#;

/// A built-in profile with a mistake in it, as a bug in mh would leave it.
const BROKEN: &str = r#"[profile]
plugins = ["js-host"]

[plugin.js-host]
memory_limit_mb = 64
cpu_timeout = 1000 # <-- here
"#;

struct Case {
    name: &'static str,
    user: &'static str,
}

const CASES: &[Case] = &[
    Case {
        name: "complete profile, no mistake",
        user: SERVER,
    },
    Case {
        name: "extends, no mistake",
        user: r#"[profile]
extends = "server"
remove = ["secrets"]

[plugin.js-host]
memory_limit_mb = 128

[plugin.llm-core]
providers = ["openai"]

[plugin.llm-core.auth]
openai = "api-key"
"#,
    },
    Case {
        name: "unknown field in a block",
        user: r#"[profile]
plugins = ["js-host"]

[plugin.js-host]
memory_limit_mb = 64
memory_limit = 64 # <-- here
"#,
    },
    Case {
        name: "unknown field, dotted key",
        user: r#"plugin.js-host.memory_limit_mb = 64
plugin.js-host.cpu_timeout = 5 # <-- here

[profile]
plugins = ["js-host"]
"#,
    },
    Case {
        name: "unknown field, inline table",
        user: r#"[profile]
plugins = ["js-host"]

[plugin]
js-host = { memory_limit_mb = 64, cpu_timeout = 5 } # <-- here
"#,
    },
    Case {
        name: "unknown field in a nested table",
        user: r#"[profile]
plugins = ["rpc-server"]

[plugin.rpc-server]
bind = "127.0.0.1:7400"
token_file = "t"
export = []

[plugin.rpc-server.tls]
cert = "c"
key = "k"
chain = "x" # <-- here
"#,
    },
    Case {
        name: "unknown field in an array of tables",
        user: r#"[profile]
plugins = ["rpc-server"]

[plugin.rpc-server]
bind = "127.0.0.1:7400"
token_file = "t"
export = []

[[plugin.rpc-server.listen]]
addr = "127.0.0.1:1"

[[plugin.rpc-server.listen]]
addr = "127.0.0.1:2"
tsl = true # <-- here
"#,
    },
    Case {
        name: "two unknown fields in one block",
        user: r#"[profile]
plugins = ["js-host"]

[plugin.js-host]
memory_limit_mb = 64
cpu_timeout = 5 # <-- here
await_timeout = 5 # <-- here
"#,
    },
    Case {
        name: "wrong type",
        user: r#"[profile]
plugins = ["js-host"]

[plugin.js-host]
memory_limit_mb = "64" # <-- here
"#,
    },
    Case {
        name: "wrong value for an enum",
        user: r#"[profile]
plugins = ["llm-core"]

[plugin.llm-core]
providers = []
default_model = "a/b"

[plugin.llm-core.auth]
openai = "oauth" # <-- here
"#,
    },
    Case {
        name: "a value that the type cannot parse",
        user: r#"[profile]
plugins = ["rpc-server"]

[plugin.rpc-server]
bind = "localhost" # <-- here
token_file = "t"
export = []
"#,
    },
    Case {
        name: "missing field, block present",
        user: r#"[profile]
plugins = ["rpc-client"]

[plugin.rpc-client] # <-- here
url = "ws://127.0.0.1:7400"
"#,
    },
    Case {
        name: "missing field, no block",
        user: r#"[profile]
plugins = [
    "js-host",
    "rpc-client", # <-- here
]

[plugin.js-host]
memory_limit_mb = 64
"#,
    },
    Case {
        name: "unknown plugin in the list",
        user: r#"[profile]
plugins = [
    "js-host",
    "llm-cor", # <-- here
]

[plugin.js-host]
memory_limit_mb = 64
"#,
    },
    Case {
        name: "block for a plugin that is not enabled",
        user: r#"[profile]
plugins = ["js-host"]

[plugin.js-host]
memory_limit_mb = 64

[plugin.js-hots] # <-- here
memory_limit_mb = 64
"#,
    },
    Case {
        name: "unknown key in [profile]",
        user: r#"[profile]
plugins = []
default = "x" # <-- here
"#,
    },
    Case {
        name: "unknown top-level table",
        user: r#"[profile]
plugins = ["js-host"]

[plugins.js-host] # <-- here
memory_limit_mb = 64
"#,
    },
    Case {
        name: "syntax error",
        user: r#"[profile]
plugins = ["js-host" "llm-core"] # <-- here
"#,
    },
    Case {
        name: "the same key twice",
        user: r#"[profile]
plugins = ["js-host"]

[plugin.js-host]
memory_limit_mb = 64
memory_limit_mb = 128 # <-- here
"#,
    },
    Case {
        name: "extends: unknown field in the user file",
        user: r#"[profile]
extends = "server"

[plugin.js-host]
cpu_timeout = 5 # <-- here
"#,
    },
    Case {
        name: "extends: wrong type in the user file",
        user: r#"[profile]
extends = "server"

[plugin.rpc-server]
export = "agent.service" # <-- here
"#,
    },
    Case {
        name: "extends: wrong value in a merged table",
        user: r#"[profile]
extends = "server"

[plugin.llm-core.auth]
anthropic = "oauth" # <-- here
"#,
    },
    Case {
        name: "extends: remove a plugin that is not there",
        user: r#"[profile]
extends = "server"
remove = ["js-hots"] # <-- here
"#,
    },
    Case {
        name: "extends: no such built-in profile",
        user: r#"[profile]
extends = "sever" # <-- here
"#,
    },
    Case {
        name: "extends together with plugins",
        user: r#"[profile]
extends = "server"
plugins = ["js-host"] # <-- here
"#,
    },
    Case {
        name: "extends: added plugin without its block",
        user: r#"[profile]
extends = "server"
add = ["rpc-client"] # <-- here
"#,
    },
    Case {
        name: "extends: block for a plugin the user removed",
        user: r#"[profile]
extends = "server"
remove = ["secrets"]

[plugin.secrets] # <-- here
var = "OTHER"
"#,
    },
    Case {
        name: "extends: the mistake is in the built-in file",
        user: r#"[profile]
extends = "broken"

[plugin.js-host]
memory_limit_mb = 128
"#,
    },
    Case {
        name: "unknown field, enum with a tag",
        user: r#"[profile]
plugins = ["secrets"]

[plugin.secrets]
kind = "env"
var = "X"
extra = 1 # <-- here
"#,
    },
    Case {
        name: "unknown field, struct with flatten",
        user: r#"[profile]
plugins = ["flat"]

[plugin.flat]
name = "x"
memory_limit_mb = 1
bogus = 2 # <-- here
"#,
    },
    Case {
        name: "wrong type, enum with a tag",
        user: r#"[profile]
plugins = ["secrets"]

[plugin.secrets]
kind = "env"
var = 5 # <-- here
"#,
    },
    Case {
        name: "wrong type, struct with flatten",
        user: r#"[profile]
plugins = ["flat"]

[plugin.flat]
name = "x"
memory_limit_mb = "1" # <-- here
"#,
    },
];

fn marked(file: &str, text: &str) -> Vec<(String, usize)> {
    text.lines()
        .enumerate()
        .filter(|(_, l)| l.contains("# <-- here"))
        .map(|(i, _)| (file.to_string(), i + 1))
        .collect()
}

/// Loads the profile and builds every plugin. Returns all errors.
fn load(user: &str, way: Way) -> (Vec<Diag>, Vec<String>) {
    let mut sources = Sources::new();
    let server = sources.add("builtin:server.toml", SERVER);
    let broken = sources.add("builtin:broken.toml", BROKEN);
    let user = sources.add("user.toml", user);
    let builtins = BTreeMap::from([("server", server), ("broken", broken)]);
    let resolved = match profile::resolve(&sources, user, &builtins, KNOWN) {
        Ok(r) => r,
        Err(diags) => return (diags, Vec::new()),
    };
    let (mut diags, mut built) = (Vec::new(), Vec::new());
    for plugin in &resolved.plugins {
        match construct(plugin.get_ref(), &resolved.config(plugin), way) {
            Ok(text) => built.push(text),
            Err(d) => diags.extend(d),
        }
    }
    (diags, built)
}

fn main() {
    let mut failed = 0;
    let mut checks = 0;
    println!("Each mistake is on a marked line. `hit` = the report names that file and line.\n");
    println!(
        "  {:<46}{:<22}{:<22}",
        "case", "deny_unknown_fields", "serde_ignored"
    );
    let mut details = Vec::new();
    for case in CASES {
        let mut expected = marked("user.toml", case.user);
        if case.user.contains("\"broken\"") {
            expected.extend(marked("builtin:broken.toml", BROKEN));
        }
        let mut row = format!("  {:<46}", case.name);
        for way in [Way::Deny, Way::Unread] {
            let (diags, _) = load(case.user, way);
            let hits = expected
                .iter()
                .filter(|(f, l)| diags.iter().any(|d| &d.file == f && d.line == *l))
                .count();
            let cell = if expected.is_empty() {
                if diags.is_empty() {
                    "no error".to_string()
                } else {
                    "ERROR".to_string()
                }
            } else if diags.is_empty() {
                "ACCEPTED".to_string()
            } else if hits == expected.len() && diags.len() == hits {
                "hit".to_string()
            } else if hits > 0 {
                format!("hit {hits} of {}", expected.len())
            } else {
                format!("line {}", diags[0].line)
            };
            row.push_str(&format!("{cell:<22}"));
            let label = if way == Way::Deny { "deny" } else { "ignored" };
            for d in &diags {
                details.push(format!(
                    "{} [{label}] {}:{}:{} {}",
                    case.name, d.file, d.line, d.column, d.message
                ));
            }
        }
        println!("{row}");
    }

    println!("\nThe messages:");
    for d in &details {
        println!("  {d}");
    }

    // What the merge produced.
    println!("\nThe merged profile of `extends, no mistake`:");
    let (diags, built) = load(CASES[1].user, Way::Unread);
    for b in &built {
        println!("  {b}");
    }
    let mut check = |name: &str, ok: bool| {
        checks += 1;
        failed += usize::from(!ok);
        println!("  [{}] {name}", if ok { "ok" } else { "FAIL" });
    };
    let all = built.join("\n");
    check("no error", diags.is_empty());
    check(
        "a field of the user replaces the built-in one",
        all.contains("memory_limit_mb: 128"),
    );
    check(
        "the other fields of the block stay",
        all.contains("cpu_timeout_ms: 1000"),
    );
    check(
        "an array is replaced as a whole",
        all.contains(r#"providers: ["openai"]"#),
    );
    check(
        "a nested table is merged key by key",
        all.contains(r#"{"anthropic": ApiKey, "openai": ApiKey}"#),
    );
    check(
        "the removed plugin is not built",
        built.len() == 3 && !all.contains("Env"),
    );
    check(
        "`~/` in a path is replaced",
        all.contains(r#"ConfigPath("/home/user/.config/mh/token")"#),
    );

    // The simplest design: the plugin gets a plain `toml::Table`.
    println!("\nFor comparison, the block handed over as a plain `toml::Table`:");
    let table: toml::Table = toml::from_str(CASES[2].user).unwrap();
    let block = table["plugin"]["js-host"].clone();
    let error = block.try_into::<strict::JsHost>().unwrap_err();
    println!("  {}", error.to_string().trim().replace('\n', " | "));
    check("that error has no position", error.span().is_none());

    println!(
        "\nA test for settings types: which tables of a valid sample accept a key the type does not have?"
    );
    const JS_HOST: &str = "memory_limit_mb = 64\n";
    const RPC_SERVER: &str = "bind = \"127.0.0.1:1\"\ntoken_file = \"t\"\nexport = []\n[tls]\ncert = \"c\"\nkey = \"k\"\n[[listen]]\naddr = \"127.0.0.1:2\"\n";
    const SECRETS: &str = "kind = \"env\"\nvar = \"X\"\n";
    const FLAT: &str = "name = \"x\"\nmemory_limit_mb = 1\n";
    let show = |found: &[String]| {
        if found.is_empty() {
            "none".to_string()
        } else {
            found.join(", ")
        }
    };
    let found = tables_that_accept_unknown_keys::<strict::RpcServer>(RPC_SERVER, Way::Deny);
    check(
        &format!("structs with deny_unknown_fields: {}", show(&found)),
        found.is_empty(),
    );
    let found = tables_that_accept_unknown_keys::<lax::RpcServer>(RPC_SERVER, Way::Unread);
    check(
        &format!("structs read through serde_ignored: {}", show(&found)),
        found.is_empty(),
    );
    let found = tables_that_accept_unknown_keys::<lax::RpcServer>(RPC_SERVER, Way::Deny);
    check(
        &format!(
            "the attribute was forgotten on every struct: {}",
            show(&found)
        ),
        found.len() == 3,
    );
    let found = tables_that_accept_unknown_keys::<strict::JsHost>(JS_HOST, Way::Deny);
    check(
        &format!("a flat struct with deny_unknown_fields: {}", show(&found)),
        found.is_empty(),
    );
    let found = tables_that_accept_unknown_keys::<strict::Secrets>(SECRETS, Way::Deny);
    check(
        &format!("enum with a tag, deny_unknown_fields: {}", show(&found)),
        found.is_empty(),
    );
    let found = tables_that_accept_unknown_keys::<lax::Secrets>(SECRETS, Way::Unread);
    check(
        &format!("enum with a tag, serde_ignored: {}", show(&found)),
        found == ["the block"],
    );
    let found = tables_that_accept_unknown_keys::<strict::Flat>(FLAT, Way::Deny);
    check(
        &format!("struct with flatten, deny_unknown_fields: {}", show(&found)),
        found == ["the block"],
    );
    let found = tables_that_accept_unknown_keys::<lax::Flat>(FLAT, Way::Unread);
    check(
        &format!("struct with flatten, serde_ignored: {}", show(&found)),
        found == ["the block"],
    );

    println!("\n{checks} checks, {failed} failed");
    std::process::exit(i32::from(failed != 0));
}
