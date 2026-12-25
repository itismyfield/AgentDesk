use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

#[derive(Default)]
pub(in crate::services::discord) struct BootHolds(Mutex<BTreeMap<String, String>>);

impl BootHolds {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, String>> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    #[cfg(unix)]
    pub(in crate::services::discord) fn hold(&self, provider: &str, kind: &str, reason: &str) {
        let reason = format!("provider:{provider}:{kind}:{}", reason.replace(' ', "_"));
        let provider = provider.to_owned();
        self.lock().insert(provider, reason);
    }

    #[cfg(unix)]
    pub(in crate::services::discord) fn release(&self, provider: &str) {
        self.lock().remove(provider);
    }

    pub(in crate::services::discord) fn health_reasons(&self) -> Vec<String> {
        self.lock().values().cloned().collect()
    }
}

fn with_holds<T>(f: impl FnOnce(&BootHolds) -> T) -> T {
    #[cfg(not(test))]
    {
        static HOLDS: std::sync::LazyLock<BootHolds> = std::sync::LazyLock::new(Default::default);
        f(&HOLDS)
    }
    #[cfg(test)]
    {
        thread_local! { static HOLDS: BootHolds = Default::default(); }
        HOLDS.with(f)
    }
}

#[cfg(unix)]
pub(in crate::services::discord) fn hold(provider: &str, kind: &str, reason: &str) {
    with_holds(|holds| holds.hold(provider, kind, reason));
}

#[cfg(unix)]
pub(in crate::services::discord) fn release(provider: &str) {
    with_holds(|holds| holds.release(provider));
}

pub(in crate::services::discord) fn health_reasons() -> Vec<String> {
    with_holds(BootHolds::health_reasons)
}
