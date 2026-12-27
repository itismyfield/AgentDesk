use super::EvidenceRegistration;

pub type Shared = std::sync::Arc<EvidenceRegistration>;

pub fn registrations_fingerprint(registrations: &[Shared]) -> Result<String, String> {
    let registrations: Vec<&EvidenceRegistration> = registrations.iter().map(|r| &**r).collect();
    serde_json::to_vec(&registrations)
        .map(|bytes| blake3::hash(&bytes).to_hex().to_string())
        .map_err(|e| e.to_string())
}
