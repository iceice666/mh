//! Native additions to the inbox in a bundled copy of mh. The menu bar process
//! receives two counts. Session names, arguments and answers stay in the main app.

#[cfg(target_os = "macos")]
#[path = "macos/mod.rs"]
mod macos;

#[cfg(target_os = "macos")]
pub(crate) use macos::start;

#[cfg(not(target_os = "macos"))]
pub(crate) fn start(
    _: &mh_core::Context,
    _: std::sync::Arc<dyn contract_ui::UiShell>,
    _: tokio::sync::watch::Receiver<(usize, usize)>,
    _: &mut gpui::App,
) {
}
