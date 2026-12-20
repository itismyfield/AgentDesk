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

type ValidateSource = fn(&Source, &Value) -> Result<(), String>;

impl Barrier {
    pub(crate) fn validate(&self, namespace: &str, ticket: &Ticket) -> Result<(), String> {
        self.validate_with_source(namespace, ticket, Source::validate)
    }

    fn validate_with_source(
        &self,
        namespace: &str,
        ticket: &Ticket,
        validate_source: ValidateSource,
    ) -> Result<(), String> {
        let source = ticket.source.as_ref().ok_or("barrier source missing")?;
        validate_source(source, &ticket.key)?;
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
    pub(in super::super) fn validate_for_other_channel(
        &self,
        registration: &Registration,
    ) -> Result<(), String> {
        if !self.closed_episode_acked() && (!self.cleanup_complete || self.outcome.is_none()) {
            return self.validate(registration);
        }
        self.validate_for_activation(registration)
    }

    pub(super) fn validate_for_activation(
        &self,
        registration: &Registration,
    ) -> Result<(), String> {
        self.validate_registration(registration)?;
        self.barrier_with_source(&registration.namespace, Source::validate_stored_identity)?;
        Ok(())
    }

    pub fn barrier(&self, namespace: &str) -> Result<Option<Barrier>, String> {
        self.barrier_with_source(namespace, Source::validate)
    }

    fn barrier_with_source(
        &self,
        namespace: &str,
        validate_source: ValidateSource,
    ) -> Result<Option<Barrier>, String> {
        self.extra
            .get("foreign_prompt_barrier")
            .map(|v| {
                let proof: Barrier =
                    serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
                proof.validate_with_source(namespace, &self.ticket, validate_source)?;
                if self.extra.get("any_key") != Some(&Value::Bool(true)) {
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

impl Settlement {
    /// The stored barrier, only while its raw value is exactly the known shape.
    pub(crate) fn known_barrier(&self, namespace: &str) -> Result<Option<Barrier>, String> {
        self.known_with_source(namespace, Source::validate)
    }

    fn known_with_source(
        &self,
        namespace: &str,
        validate: ValidateSource,
    ) -> Result<Option<Barrier>, String> {
        let Some(barrier) = self.barrier_with_source(namespace, validate)? else {
            return Ok(None);
        };
        let raw = serde_json::to_value(&barrier).map_err(|e| e.to_string())?;
        Ok((self.extra.get("foreign_prompt_barrier") == Some(&raw)).then_some(barrier))
    }

    /// A native result crosses the barrier stored now only as its exact interrupt supersession.
    pub fn admits_native(&self, namespace: &str, outcome: &Outcome) -> Result<(), String> {
        self.admitted_barrier(namespace, Some(outcome), Source::validate)
            .map(drop)
    }

    pub fn stored_barrier(&self, namespace: &str) -> Result<Option<(Barrier, String)>, String> {
        self.admitted_barrier(
            namespace,
            self.outcome.as_ref(),
            Source::validate_stored_identity,
        )
    }

    fn admitted_barrier(
        &self,
        namespace: &str,
        outcome: Option<&Outcome>,
        validate: ValidateSource,
    ) -> Result<Option<(Barrier, String)>, String> {
        let proof = outcome
            .and_then(|o| o.extra.get("native_proof"))
            .unwrap_or(&Value::Null);
        if !self.extra.contains_key("foreign_prompt_barrier") && proof["supersedes"].is_null() {
            return Ok(None);
        }
        let refused = "native execution crosses foreign prompt barrier";
        let barrier = self
            .known_with_source(namespace, validate)
            .ok()
            .flatten()
            .ok_or(refused)?;
        let digest = barrier.digest()?;
        if let Some(outcome) = outcome {
            let claim: Supersession =
                serde_json::from_value(proof["supersedes"].clone()).map_err(|_| refused)?;
            if outcome.disposition != Disposition::Cancelled
                || outcome.range != Some([barrier.membership_range[1], barrier.foreign_range[1]])
                || proof["range"] != json!(outcome.range)
                || proof["disposition"] != json!(outcome.disposition)
                || !proof["run"].is_object()
                || claim.barrier_digest != digest
                || claim.interrupt_row != barrier.foreign_row
                || proof["namespace"] != *namespace
                || proof["ticket"] != json!(self.ticket)
                || proof["membership_row"] != *barrier.membership_row
                || proof["membership_range"] != json!(barrier.membership_range)
                || proof["closer_range"] != json!(barrier.foreign_range)
            {
                return Err(refused.into());
            }
        }
        Ok(Some((barrier, digest)))
    }
}
