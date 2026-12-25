//! A source observation can withhold execution attribution without changing delivery settlement.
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

impl Barrier {
    pub(in super::super) fn validate(
        &self,
        namespace: &str,
        ticket: &Ticket,
    ) -> Result<(), String> {
        let source = ticket.source.as_ref().ok_or("barrier source missing")?;
        source.validate_stored_identity(&ticket.key)?;
        if self.namespace != namespace
            || self.ticket != *ticket
            || self.membership_row.is_empty()
            || self.foreign_row.is_empty()
            || self.membership_row == self.foreign_row
            || self.foreign_hashes.is_empty()
            || self.membership_range[0] < source.offset
            || self.membership_range[0] >= self.membership_range[1]
            || self.membership_range[1] > self.foreign_range[0]
            || self.foreign_range[0] >= self.foreign_range[1]
            || self.foreign_range[1] > self.through
            || self.registrations_fingerprint.is_empty()
        {
            return Err("foreign prompt barrier identity/range mismatch".into());
        }
        Ok(())
    }
}

impl Settlement {
    pub(in super::super) fn validate_for_activation(
        &self,
        registration: &Registration,
    ) -> Result<(), String> {
        self.validate_registration(registration)?;
        self.barrier(&registration.namespace).map(drop)
    }

    pub fn barrier(&self, namespace: &str) -> Result<Option<Barrier>, String> {
        self.extra
            .get("foreign_prompt_barrier")
            .map(|v| {
                let proof: Barrier = serde_json::from_value(v).map_err(|e| e.to_string())?;
                proof.validate(namespace, &self.ticket)?;
                if !self.extra.is_true("any_key") {
                    return Err("barrier has no key receipt".into());
                }
                Ok(proof)
            })
            .transpose()
    }
}

/// A stored barrier whose foreign row was the strict interrupt that closed the member's own run.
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
