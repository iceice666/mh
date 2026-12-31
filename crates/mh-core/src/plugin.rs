use async_trait::async_trait;

use crate::context::Context;
use crate::service::ServiceKey;

/// A plugin. All features of mh are plugins.
///
/// A plugin gets its configuration in its own constructor. The core has no
/// configuration interface.
#[async_trait]
pub trait Plugin: Send + Sync + std::any::Any {
    /// The name and the Services of this plugin. Must be stable across validation
    /// and installation of the plugin.
    fn manifest(&self) -> Manifest;

    /// Sets the plugin up. The runtime calls it when all of `requires` are available.
    ///
    /// Services and handlers registered here take effect together when `apply` returns
    /// `Ok`. If it returns an error or panics, everything it registered is undone.
    /// The runtime can drop this future at an `.await` when a required Service is
    /// withdrawn or the plugin is disabled. There is no time limit for that: an
    /// `apply` that blocks its thread also blocks `disable` and `shutdown`.
    async fn apply(&self, ctx: Context) -> anyhow::Result<()>;
}

/// What a plugin is called, what it needs and what it provides.
#[derive(Clone, Debug)]
pub struct Manifest {
    pub name: &'static str,
    /// `apply` is called only when all of these are available.
    pub requires: Vec<ServiceKey>,
    /// `apply` must provide all of these.
    pub provides: Vec<ServiceKey>,
}

impl Manifest {
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            requires: Vec::new(),
            provides: Vec::new(),
        }
    }

    /// Adds `T` to `requires`.
    pub fn requires<T: ?Sized + 'static>(mut self) -> Self {
        self.requires.push(ServiceKey::of::<T>());
        self
    }

    /// Adds `T` to `provides`.
    pub fn provides<T: ?Sized + 'static>(mut self) -> Self {
        self.provides.push(ServiceKey::of::<T>());
        self
    }
}

/// Where a plugin is in its lifecycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PluginState {
    /// Waiting for the Services in `requires`.
    Pending,
    /// `apply` is running.
    Applying,
    /// `apply` returned `Ok`.
    Active,
    /// The scope is being disposed.
    Disposing,
    /// `apply` returned an error or panicked. The runtime does not try again by itself.
    Failed,
    /// Turned off with [`Runtime::disable`](crate::Runtime::disable).
    Disabled,
    /// A step of the dispose was abandoned. The plugin stays off until the process
    /// restarts.
    Unclean,
}

/// The state of one plugin, from [`Runtime::status`](crate::Runtime::status).
#[derive(Clone, Debug)]
pub struct PluginStatus {
    pub name: String,
    pub state: PluginState,
    /// The Services a `Pending` plugin still waits for.
    pub waiting_for: Vec<ServiceKey>,
    /// Why the plugin is `Failed` or `Unclean`.
    pub error: Option<String>,
}
