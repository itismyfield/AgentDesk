use super::super::terminate_hook_tests::ProbeSlot;
use super::Cache;
use std::cell::{Cell, RefCell};
use std::sync::Arc;

thread_local! {
    static CACHE: RefCell<Arc<Cache>> = RefCell::default();
    pub static AFTER_FINAL_PROOF: ProbeSlot = const { RefCell::new(None) };
    pub static CAS_ATTEMPTS: Cell<usize> = const { Cell::new(0) };
}

pub(super) fn cache_store() -> Arc<Cache> {
    CACHE.with_borrow(Arc::clone)
}

pub fn fixture_cache() -> (impl Drop, impl Fn() + Send + Sync + 'static) {
    struct Restore(Arc<Cache>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CACHE.set(self.0.clone());
        }
    }

    let store = Arc::<Cache>::default();
    let restore = Restore(CACHE.replace(store.clone()));
    (restore, move || CACHE.set(store.clone()))
}
