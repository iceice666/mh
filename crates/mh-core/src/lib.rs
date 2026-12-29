//! The mh runtime core.
//!
//! The core does four things: plugin lifecycle, Services, events and tasks. Each plugin
//! instance owns a scope. Everything a plugin does through its [`Context`] is recorded
//! on that scope and undone in reverse when the plugin is unloaded.
//!
//! The specification is `plans/runtime-core.md`.

mod callback;
mod context;
mod error;
mod event;
mod plugin;
mod runtime;
mod scope;
mod service;

pub use async_trait::async_trait;
pub use tokio_util::sync::CancellationToken;

pub use crate::callback::{Callback, Gone};
pub use crate::context::Context;
pub use crate::error::{Error, Result};
pub use crate::event::{
    Event, EventMode, Handler, HandlerOpts, Intercept, Interception, Notification, RejectCause,
    Rejected,
};
pub use crate::plugin::{Manifest, Plugin, PluginState, PluginStatus};
pub use crate::runtime::{Limits, Runtime};
pub use crate::service::ServiceKey;
