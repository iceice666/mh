//! Reads profiles, gives each plugin its settings, and knows where mh keeps its files.
//!
//! The specification is `plans/profiles.md`.

mod config;
mod document;
mod form;
mod paths;
mod profile;
mod source;

pub use crate::config::{NoSettings, PluginConfig};
pub use crate::document::Document;
pub use crate::form::Form;
pub use crate::paths::{Paths, PathsError, env_key};
pub use crate::profile::{Enabled, Profile, Profiles};
pub use crate::source::{ConfigError, Sources};
