use std::any::{Any, TypeId, type_name};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// Identifies a Service by the type of its contract trait.
///
/// ```
/// # use mh_core::ServiceKey;
/// trait Clock: Send + Sync {}
/// let key = ServiceKey::of::<dyn Clock>();
/// assert!(key.type_name().ends_with("Clock"));
/// ```
#[derive(Clone, Copy)]
pub struct ServiceKey {
    id: TypeId,
    name: &'static str,
}

impl ServiceKey {
    pub fn of<T: ?Sized + 'static>() -> Self {
        Self {
            id: TypeId::of::<T>(),
            name: type_name::<T>(),
        }
    }

    /// The name of the type, for people. Two different keys can have the same name.
    pub fn type_name(&self) -> &'static str {
        self.name
    }
}

impl PartialEq for ServiceKey {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for ServiceKey {}

impl Hash for ServiceKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl fmt::Debug for ServiceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name)
    }
}

impl fmt::Display for ServiceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name)
    }
}

/// Counts the `Arc`s that still point to a Service after the runtime dropped its own.
pub(crate) type LeakProbe = Box<dyn FnOnce() -> usize + Send>;

/// One provided Service: an `Arc<T>` whose type is known only to `provide` and `require`.
pub(crate) struct ServiceEntry {
    /// Index of the plugin that provides it.
    pub(crate) provider: usize,
    /// The provider is being disposed. Dependency resolution treats the Service as gone.
    pub(crate) withdrawing: bool,
    /// Holds an `Arc<T>`.
    value: Box<dyn Any + Send + Sync>,
    into_probe: fn(Box<dyn Any + Send + Sync>) -> LeakProbe,
}

impl ServiceEntry {
    pub(crate) fn new<T: ?Sized + Send + Sync + 'static>(provider: usize, service: Arc<T>) -> Self {
        Self {
            provider,
            withdrawing: false,
            value: Box::new(service),
            into_probe: |value| {
                let service = value
                    .downcast::<Arc<T>>()
                    .unwrap_or_else(|_| unreachable!("the entry was built from an Arc<T>"));
                let weak = Arc::downgrade(&service);
                drop(service);
                Box::new(move || weak.strong_count())
            },
        }
    }

    pub(crate) fn get<T: ?Sized + Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.value.downcast_ref::<Arc<T>>().cloned()
    }

    /// Drops the runtime's `Arc` and returns a probe for the ones that are left.
    pub(crate) fn release(self) -> LeakProbe {
        (self.into_probe)(self.value)
    }
}
