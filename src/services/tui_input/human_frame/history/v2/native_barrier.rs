use super::*;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Barrier {
    pub namespace: String,
    pub ticket: Ticket,
    pub membership_range: [u64; 2],
    pub membership_row: String,
    pub foreign_range: [u64; 2],
    pub foreign_row: String,
    pub foreign_hashes: Vec<String>,
    pub through: u64,
    pub registrations_fingerprint: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Supersession {
    pub(crate) barrier_digest: String,
    pub(crate) interrupt_row: String,
}

impl Barrier {
    pub(crate) fn digest(&self) -> Result<String, String> {
        serde_json::to_vec(self)
            .map(|bytes| blake3::hash(&bytes).to_hex().to_string())
            .map_err(|e| e.to_string())
    }
}
