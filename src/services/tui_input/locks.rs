use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
type Slot = (parking_lot::Mutex<()>, Mutex<()>);
pub(crate) struct KeyedMutexTable(LazyLock<dashmap::DashMap<String, Arc<Slot>>>);
impl KeyedMutexTable {
    pub(crate) const fn new() -> Self {
        Self(LazyLock::new(dashmap::DashMap::new))
    }
    pub(crate) fn with_lock<R>(&self, key: &str, operation: impl FnOnce() -> R) -> R {
        let lock = self.0.entry(key.to_owned()).or_default().clone();
        let _serial = lock.0.lock();
        let _guard = lock.1.lock().unwrap_or_else(|e| e.into_inner());
        operation()
    }
    pub(crate) fn wait<R>(&self, key: &str, wait: Duration, op: impl FnOnce() -> R) -> Option<R> {
        let lock = self.0.try_entry(key.to_owned())?.or_default().clone();
        let _serial = lock.0.try_lock_for(wait)?;
        let _guard = lock.1.try_lock().ok()?;
        Some(op())
    }
}
