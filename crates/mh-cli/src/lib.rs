//! Puts the plugins of a profile together and runs them.

pub mod log;
pub mod plugins;
mod run;

#[cfg(feature = "gui")]
pub use crate::plugins::Window;
pub use crate::plugins::{BUILT_IN_PROFILES, Host, Table, build};
pub use crate::run::{Launch, auth, launch, push, run, serve, stop};
