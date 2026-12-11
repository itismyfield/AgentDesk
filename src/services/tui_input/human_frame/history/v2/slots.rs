use super::*;

pub(super) fn same_key(registration: &Registration, namespace: &str, key: &Value) -> bool {
    #[cfg(test)]
    tests::KEY_WORK.with(|n| n.set(n.get() + 1));
    registration.namespace == namespace && registration.key == *key
}

#[cfg(test)]
pub(super) mod tests {
    thread_local! {
        pub(in super::super) static KEY_WORK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    pub(in super::super) fn key_work() -> usize {
        KEY_WORK.with(std::cell::Cell::get)
    }
}
