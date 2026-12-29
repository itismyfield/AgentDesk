use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

struct BootHolds(Mutex<BTreeMap<String, String>>);

static HOLDS: BootHolds = BootHolds(Mutex::new(BTreeMap::new()));

impl BootHolds {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, String>> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }
}

#[cfg(unix)]
pub fn hold(provider: &str, kind: &str, reason: &str) {
    let reason = format!("provider:{provider}:{kind}:{}", reason.replace(' ', "_"));
    HOLDS.lock().insert(provider.to_owned(), reason);
}

#[cfg(unix)]
pub fn release(provider: &str) {
    HOLDS.lock().remove(provider);
}

pub fn health_reasons() -> Vec<String> {
    HOLDS.lock().values().cloned().collect()
}
