use crate::service::ServiceKey;

/// The result of a call into the core.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// An error from the core itself.
///
/// Errors from plugin code (`apply`, event handlers) are `anyhow::Error`. This type
/// converts into it with `?`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The scope is being disposed or has been disposed.
    #[error("scope `{0}` has ended")]
    ScopeClosed(String),

    /// `provide` or `require` was called with a key that the manifest does not list.
    #[error("plugin `{plugin}` does not list `{key}` in the `{list}` of its manifest")]
    NotDeclared {
        plugin: String,
        key: ServiceKey,
        /// `"provides"` or `"requires"`.
        list: &'static str,
    },

    /// The Service is not there, or its provider is being disposed.
    #[error("Service `{0}` is not available")]
    ServiceUnavailable(ServiceKey),

    /// A child scope called `provide`.
    #[error("child scope `{0}` cannot provide a Service")]
    ProvideInChild(String),

    /// `provide` was called after `apply` returned.
    #[error("plugin `{plugin}` can provide `{key}` only while `apply` runs")]
    ProvideOutsideApply { plugin: String, key: ServiceKey },

    /// `provide` was called twice with the same key.
    #[error("plugin `{plugin}` already provided `{key}`")]
    AlreadyProvided { plugin: String, key: ServiceKey },

    /// `activate` or `dispose` was called on the scope of a plugin. The runtime manages
    /// that scope.
    #[error("`{0}` is the scope of a plugin, not a child scope")]
    NotChildScope(String),

    /// A child scope with this name is still alive.
    #[error("scope `{scope}` already has a child named `{name}`")]
    DuplicateChild { scope: String, name: String },

    /// A child scope with this name did not end cleanly, so the name cannot be used again.
    #[error("the child `{name}` of scope `{scope}` did not end cleanly and cannot be opened again")]
    ChildUnclean { scope: String, name: String },

    /// A plugin name or child scope name is empty or contains `/`.
    #[error("`{0}` is not a valid name: it must not be empty and must not contain `/`")]
    InvalidName(String),

    /// A step of the dispose was abandoned because it took too long.
    #[error("scope `{0}` did not end cleanly")]
    DisposeTimedOut(String),

    /// Two plugins have the same name.
    #[error("there are two plugins named `{0}`")]
    DuplicatePlugin(String),

    /// The call is only possible before `Runtime::start`.
    #[error("the runtime has already started")]
    AlreadyStarted,

    #[error("the runtime has not started")]
    NotStarted,

    #[error("plugin `{plugin}` failed to start: {reason}")]
    ApplyFailed { plugin: String, reason: String },

    #[error("cannot reconfigure: {0}")]
    Reconfigure(String),

    /// `Runtime::shutdown` was called.
    #[error("the runtime has shut down")]
    ShutDown,

    /// No plugin with this name was added.
    #[error("there is no plugin named `{0}`")]
    UnknownPlugin(String),

    /// The plugin did not end cleanly. It stays off until the process restarts.
    #[error("plugin `{0}` did not end cleanly and cannot be used until the process restarts")]
    Unclean(String),

    /// Two plugins list the same Service in `provides`.
    #[error("plugins `{first}` and `{second}` both provide `{key}`")]
    DuplicateProvider {
        key: ServiceKey,
        first: String,
        second: String,
    },

    /// The `requires` of these plugins form a cycle.
    #[error("the plugins {} require each other in a cycle", .0.join(" -> "))]
    DependencyCycle(Vec<String>),
}
