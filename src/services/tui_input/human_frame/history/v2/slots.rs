use super::*;

pub(super) fn same_key(registration: &Registration, namespace: &str, key: &Value) -> bool {
    key_observation::count();
    registration.namespace == namespace && registration.key == *key
}

#[cfg(all(test, unix))]
mod key_observation {
    pub(super) use super::tests::count;
}

#[cfg(not(all(test, unix)))]
mod key_observation {
    #[inline(always)]
    pub(super) fn count() {}
}

#[cfg(all(test, unix))]
pub(super) mod tests {
    thread_local! {
        static KEY_WORK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    pub(super) fn count() {
        KEY_WORK.with(|n| n.set(n.get() + 1));
    }

    pub(in super::super) fn key_work() -> usize {
        KEY_WORK.with(std::cell::Cell::get)
    }
}
