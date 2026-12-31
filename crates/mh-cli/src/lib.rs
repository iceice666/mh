//! Puts the plugins of a profile together and runs them.

#[cfg(all(feature = "gui", target_os = "macos"))]
pub mod app;
mod daemon;
pub mod log;
pub mod plugins;
mod reload;
mod run;

pub use crate::daemon::{Request as DaemonRequest, daemon};
#[cfg(feature = "gui")]
pub use crate::plugins::Window;
pub use crate::plugins::{BUILT_IN_PROFILES, Host, Table, build, worktrees};
pub use crate::run::{Launch, auth, launch, push, run, serve, stop};
