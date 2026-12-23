use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

// Revision ownership survives the weak source lock and is never evicted.
static REVISIONS: LazyLock<Mutex<HashMap<String, Option<u64>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    // REVISIONS critical sections open on this thread; other test threads may hold it meanwhile.
    static REVISIONS_HELD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-support"))]
struct RevisionsHeld;

#[cfg(any(test, feature = "test-support"))]
impl RevisionsHeld {
    fn enter() -> Self {
        REVISIONS_HELD.with(|depth| depth.set(depth.get() + 1));
        Self
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for RevisionsHeld {
    fn drop(&mut self) {
        REVISIONS_HELD.with(|depth| depth.set(depth.get() - 1));
    }
}

pub(crate) fn invalidate_source(key: &str) {
    #[cfg(any(test, feature = "test-support"))]
    let _held = RevisionsHeld::enter();
    let mut revisions = REVISIONS.lock().unwrap_or_else(|error| error.into_inner());
    let revision = revisions.entry(key.to_owned()).or_insert(Some(0));
    *revision = revision.and_then(|value| value.checked_add(1));
}

/// The revision [`invalidate_source`] last left for `key`; `None` once it overflowed.
pub(crate) fn revision(key: &str) -> Option<u64> {
    #[cfg(any(test, feature = "test-support"))]
    let _held = RevisionsHeld::enter();
    REVISIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(key)
        .copied()
        .unwrap_or(Some(0))
}

#[cfg(test)]
pub(crate) fn assert_revision_unlocked_for_tests() {
    assert!(
        REVISIONS_HELD.with(std::cell::Cell::get) == 0,
        "revision mutex must not cover file IO"
    );
}

#[cfg(test)]
#[path = "source_read_proof_tests.rs"]
pub(crate) mod tests;
