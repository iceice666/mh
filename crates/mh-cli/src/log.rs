//! The log file of the program.

use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::sync::Mutex;

use anyhow::Context as _;
use tracing::level_filters::LevelFilter;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::layer::{Layer as _, SubscriberExt as _};

/// Writes to `<state>/mh.log`. `level` is the value of `MH_LOG`: `off`, `error`,
/// `warn`, `info` (the default), `debug` or `trace`.
pub fn start(state_dir: &Path, level: Option<&str>) -> anyhow::Result<()> {
    let level: LevelFilter = match level {
        None | Some("") => LevelFilter::INFO,
        Some(text) => text
            .parse()
            .with_context(|| format!("MH_LOG has the unknown level `{text}`"))?,
    };
    let path = state_dir.join("mh.log");
    let mut options = OpenOptions::new();
    options.create(true).append(true).mode(0o600);
    let file = options
        .open(&path)
        .with_context(|| format!("cannot open the log file {}", path.display()))?;
    // At their lower levels, the HTTP libraries write down whole requests.
    let http = level.min(LevelFilter::WARN);
    let filter = [
        "h2",
        "hyper",
        "hyper_util",
        "reqwest",
        "rustls",
        "tokio_tungstenite",
        "tungstenite",
    ]
    .into_iter()
    .fold(Targets::new().with_default(level), |filter, name| {
        filter.with_target(name, http)
    });
    let layer = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_writer(Mutex::new(file))
        .with_filter(filter);
    let subscriber = tracing_subscriber::registry().with(layer);
    tracing::subscriber::set_global_default(subscriber).context("the log was already started")
}
