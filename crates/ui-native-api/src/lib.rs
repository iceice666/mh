//! The app loop of gpui, the way to it from the plugins, the contract for their views,
//! and how these look. The specification is `plans/ui.md`.
//!
//! gpui has the main thread and its own executor. The plugins run on tokio. Work goes
//! to the main thread through [`UiThread`], and from a view to tokio through
//! [`on_runtime`] and [`follow`].

mod bundle;
pub mod look;
#[cfg(feature = "test-support")]
pub mod testing;
mod thread;
mod view;
mod work;

pub use crate::bundle::app_bundle;
pub use crate::thread::{UiGone, UiLoop, UiThread, ui_thread};
pub use crate::view::{Badge, ViewFactory, ViewHost, ViewInfo};
pub use crate::work::{Followed, follow, on_runtime};
