//! One version of one plugin, from its source to its end.

use std::collections::{BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use js_engine::{Engine, InvokeError, InvokeOpts, Level, Program, StopReason};
use mh_core::Context;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::bridge::{Bridge, SERVICES, Scope};
use crate::source::Source;
use crate::{API, Permissions, Shared};

/// Recent diagnostics for one slot, across hot reloads. Bound both count and size.
#[derive(Clone, Default)]
pub struct Log(Arc<Mutex<VecDeque<String>>>);

impl Log {
    pub fn push(&self, text: &str) {
        let mut lines = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if lines.len() >= 100 {
            lines.pop_front();
        }
        lines.push_back(text[..text.floor_char_boundary(2048)].to_string());
    }

    pub fn read(&self) -> Value {
        let lines = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        json!(*lines)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    name: String,
    #[serde(rename = "api")]
    _api: u64,
    #[serde(default)]
    requires: BTreeSet<String>,
    #[serde(default)]
    permissions: Permissions,
}

/// The modules of a plugin were run, but not its `apply`. It has registered nothing yet.
pub struct Loaded {
    engine: Engine,
    bridge: Arc<Bridge>,
    manifest: Manifest,
}

/// A plugin that works. Its scope is a child of the scope of `js-host`.
pub struct Running {
    engine: Engine,
    ctx: Context,
    pub permissions: Arc<Permissions>,
}

/// Stops an engine that did not come into a scope.
struct Guard(Option<Engine>);

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(engine) = &self.0 {
            engine.stop();
        }
    }
}

impl Loaded {
    /// `dir` is for the log, because the name is not known yet.
    pub async fn new(
        shared: &Arc<Shared>,
        dir: &str,
        source: &Source,
        draft: Option<&Permissions>,
        log: Log,
    ) -> Result<Self, String> {
        let bridge = Arc::new(Bridge::new(shared.clone(), log.clone()));
        let plugin = dir.to_string();
        let program = Program {
            glue: include_str!("glue.js"),
            modules: source.modules.clone(),
            log: Box::new(move |level, text| {
                log.push(&format!("{level:?}: {text}"));
                match level {
                    Level::Debug => tracing::debug!(%plugin, "{text}"),
                    Level::Info => tracing::info!(%plugin, "{text}"),
                    Level::Warn => tracing::warn!(%plugin, "{text}"),
                    Level::Error => tracing::error!(%plugin, "{text}"),
                }
            }),
        };
        let name = format!("js-{dir}");
        let started = Engine::start(&name, program, shared.limits, bridge.clone());
        let (engine, driver) = started.map_err(|e| format!("cannot start a thread: {e}"))?;
        let mut guard = Guard(Some(engine.clone()));
        let _ = bridge.engine.set(engine.clone());
        // In the scope of `js-host`, not in the child: the effects of the plugin still
        // need it, and they run after the tasks of the child have ended.
        shared.ctx.spawn(driver).map_err(|e| e.to_string())?;

        let manifest = invoke(shared, &engine, "evaluate", json!(source.entry)).await?;
        let manifest = check(manifest)?;
        shared
            .policy
            .check(dir, &manifest.name, &manifest.permissions, draft)?;
        guard.0 = None;
        Ok(Self {
            engine,
            bridge,
            manifest,
        })
    }

    /// Runs `apply` in a new scope.
    pub async fn apply(self, shared: &Arc<Shared>) -> Result<Running, String> {
        let mut guard = Guard(Some(self.engine.clone()));
        let child = shared.ctx.child(&self.manifest.name);
        let ctx = child.map_err(|e| e.to_string())?;
        let engine = self.engine.clone();
        let path = ctx.path().to_string();
        let close = async move {
            if !engine.close().await {
                tracing::warn!(
                    scope = %path,
                    "the thread of a JS plugin is still busy, so it is left alone"
                );
            }
        };
        ctx.effect(close).map_err(|e| e.to_string())?;
        guard.0 = None;
        let permissions = Arc::new(self.manifest.permissions);
        let scope = Scope {
            permissions: permissions.clone(),
            ctx: ctx.clone(),
            requires: self.manifest.requires,
        };
        let _ = self.bridge.scope.set(scope);

        let mut result = invoke(shared, &self.engine, "apply", Value::Null).await;
        if result.is_ok()
            && let Err(error) = ctx.activate()
        {
            result = Err(error.to_string());
        }
        match result {
            Ok(_) => Ok(Running {
                engine: self.engine,
                permissions,
                ctx,
            }),
            Err(error) => {
                dispose(&ctx).await;
                Err(error)
            }
        }
    }
}

impl Running {
    /// Waits until the plugin breaks a limit.
    pub async fn stopped(&self) -> StopReason {
        self.engine.stopped().await
    }

    pub async fn dispose(self) {
        dispose(&self.ctx).await;
    }
}

async fn dispose(ctx: &Context) {
    if let Err(error) = ctx.dispose().await {
        // The name stays in use, so the plugin cannot be loaded again.
        tracing::warn!(scope = ctx.path(), %error, "a JS plugin did not end cleanly");
    }
}

async fn invoke(
    shared: &Shared,
    engine: &Engine,
    function: &str,
    args: Value,
) -> Result<Value, String> {
    let opts = InvokeOpts {
        limit: Some(shared.await_limit),
        on_call: None,
    };
    let result = engine.invoke(function, args, opts).await;
    result.map_err(|error| match error {
        // The author of the plugin wants to know the place.
        InvokeError::Thrown(thrown) if !thrown.stack.is_empty() => {
            format!("{}\n{}", thrown.message, thrown.stack.trim_end())
        }
        InvokeError::Stopped(reason) => reason.to_string(),
        other => other.to_string(),
    })
}

fn check(manifest: Value) -> Result<Manifest, String> {
    if manifest.is_null() {
        return Err("it does not export a `manifest`".to_string());
    }
    // First, because another version can have other fields.
    let api = &manifest["api"];
    if *api != API {
        return Err(match api {
            Value::Null => "the manifest has no `api`".to_string(),
            api => format!(
                "it is for version {api} of the interface for plugins, and this mh has version {API}"
            ),
        });
    }
    let manifest: Manifest =
        serde_json::from_value(manifest).map_err(|e| format!("the manifest is wrong: {e}"))?;
    let mut requires = manifest.requires.iter();
    if let Some(other) = requires.find(|name| !SERVICES.contains(&name.as_str())) {
        let services = SERVICES.join("`, `");
        return Err(format!(
            "a plugin cannot require `{other}`, only `{services}`"
        ));
    }
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manifest_is_checked() {
        let error = |manifest| check(manifest).unwrap_err();
        assert!(error(Value::Null).contains("does not export"));
        assert!(error(json!({ "name": "a" })).contains("no `api`"));
        let other = error(json!({ "name": "a", "api": 2, "new": 1 }));
        assert_eq!(
            other,
            "it is for version 2 of the interface for plugins, and this mh has version 1"
        );
        assert!(error(json!({ "name": "a", "api": 1, "require": [] })).contains("`require`"));
        let other = error(json!({ "name": "a", "api": 1, "requires": ["session.store"] }));
        assert!(other.contains("cannot require `session.store`"), "{other}");
        check(json!({ "name": "a", "api": 1, "requires": ["ui.registry"] })).unwrap();
    }
}
