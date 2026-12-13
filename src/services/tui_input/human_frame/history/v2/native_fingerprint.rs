//! The registrations fingerprint a barrier and an observation carry, counted for the cost tests.
use super::EvidenceRegistration;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static FINGERPRINTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub type Shared = std::sync::Arc<EvidenceRegistration>;

pub fn registrations_fingerprint(registrations: &[Shared]) -> Result<String, String> {
    #[cfg(any(test, feature = "test-support"))]
    FINGERPRINTS.with(|n| n.set(n.get() + 1));
    let registrations: Vec<&EvidenceRegistration> = registrations.iter().map(|r| &**r).collect();
    serde_json::to_vec(&registrations)
        .map(|bytes| blake3::hash(&bytes).to_hex().to_string())
        .map_err(|e| e.to_string())
}

/// Fingerprints computed on this thread so far.
#[cfg(any(test, feature = "test-support"))]
pub fn fingerprints_on_thread() -> usize {
    FINGERPRINTS.with(std::cell::Cell::get)
}
