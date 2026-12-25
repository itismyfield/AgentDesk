use std::sync::{Arc, LazyLock, Mutex};
pub(crate) struct KeyedMutexTable(LazyLock<dashmap::DashMap<String, Arc<Mutex<()>>>>);
impl KeyedMutexTable {
    pub(crate) const fn new() -> Self {
        Self(LazyLock::new(dashmap::DashMap::new))
    }
    pub(crate) fn lock_arc(&self, key: &str) -> Arc<Mutex<()>> {
        self.0.entry(key.to_owned()).or_default().clone()
    }
    pub(crate) fn with_lock<R>(&self, key: &str, operation: impl FnOnce() -> R) -> R {
        let lock = self.lock_arc(key);
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let result = operation();
        drop(guard);
        result
    }
    pub(crate) fn try_with_lock<R>(&self, key: &str, operation: impl FnOnce() -> R) -> Option<R> {
        let lock = self.0.try_entry(key.to_owned())?.or_default().clone();
        let guard = lock.try_lock().ok()?;
        let result = operation();
        drop(guard);
        Some(result)
    }
}
