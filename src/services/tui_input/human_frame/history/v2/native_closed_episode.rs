use super::*;

const PROOF: &str = "closed_episode_proof";
const ACK: &str = "closed_episode_ack";

impl Settlement {
    pub fn closed_episode_proof(&self) -> Option<&Value> {
        self.extra.get(PROOF)
    }

    pub fn closed_episode_acked(&self) -> bool {
        self.cleanup_complete
            && self.outcome.is_none()
            && self.closed_episode_proof().is_some_and(|proof| {
                digest(&self.ticket, proof)
                    .ok()
                    .is_some_and(|value| self.extra.get(ACK) == Some(&value))
            })
    }

    #[cfg(unix)]
    pub(super) fn validate_closed_episode(&self, namespace: &str) -> Result<(), String> {
        let Some(proof) = self.closed_episode_proof() else {
            return if self.extra.contains_key(ACK) {
                Err("closed episode acknowledgement lacks proof".into())
            } else {
                Ok(())
            };
        };
        let ticket = &self.ticket;
        let episode = ticket
            .owning_episode
            .as_ref()
            .ok_or("closed episode owner missing")?;
        let source = ticket
            .source
            .as_ref()
            .ok_or("closed episode source missing")?;
        source.validate_stored_identity(&ticket.key)?;
        let row = &proof["row"];
        let start = proof["start"]
            .as_u64()
            .ok_or("closed episode start missing")?;
        if !namespace
            .strip_prefix("claude/")
            .is_some_and(|token| !token.is_empty())
            || source.provider != "claude"
            || source.target["host"] != "herdr"
            || row["provider"] != "claude"
            || row["channel_id"] != ticket.channel_id
            || row["user_msg_id"] != episode.user_message_id
            || row["born_generation"] != episode.generation
            || row["turn_nonce"] != episode.turn_nonce
            || row["session_id"] != source.session_id
            || row["output_path"].as_str() != source.transcript.to_str()
            || row["hosted_execution_nonce"] != source.target["execution_nonce"]
            || row["started_at"].as_str().is_none_or(str::is_empty)
            || proof["file"] != json!(source.file)
            || start < source.offset
            || proof["end"].as_u64().is_none_or(|end| end <= start)
            || self.outcome.is_some()
            || self.not_sent()
            || self.extra.get("any_key") != Some(&Value::Bool(true))
            || self.extra.contains_key("foreign_prompt_barrier")
            || self.extra.contains_key("control_intent")
            || ((self.cleanup_complete || self.extra.contains_key(ACK))
                && !self.closed_episode_acked())
        {
            return Err("closed episode proof does not own this settlement".into());
        }
        Ok(())
    }
}

fn digest(ticket: &Ticket, proof: &Value) -> Result<Value, String> {
    serde_json::to_vec(&(ticket, proof))
        .map(|bytes| Value::String(blake3::hash(&bytes).to_hex().to_string()))
        .map_err(|e| e.to_string())
}

#[cfg(unix)]
impl Registry {
    pub fn try_prove_closed_episode(
        &self,
        namespace: &str,
        ticket: &Ticket,
        proof: &Value,
        revision: u64,
    ) -> Result<(), String> {
        self.try_control_transaction_at_cache(
            ticket,
            |cache| {
                if cache.channel_revision(ticket.channel_id)? != revision {
                    return Err("closed episode registrations changed".into());
                }
                let state = cache.state().ok_or("history cache unavailable")?;
                let mut settlement = settlement(state, namespace, ticket)?.clone();
                if let Some(old) = settlement.closed_episode_proof() {
                    if old != proof || settlement.closed_episode_acked() {
                        return Err("closed episode proof changed or already settled".into());
                    }
                } else {
                    settlement.extra.insert(PROOF.into(), proof.clone());
                }
                settlement.validate_closed_episode(namespace)
            },
            |state, ()| {
                control::with_settlement(state, namespace, &ticket.key, |native| {
                    native.extra.insert(PROOF.into(), proof.clone());
                })?;
                Ok(())
            },
        )
    }

    pub fn try_ack_closed_episode(
        &self,
        namespace: &str,
        ticket: &Ticket,
        proof: &Value,
    ) -> Result<bool, String> {
        self.try_control_transaction_checked(
            ticket,
            |state| {
                let current = settlement(state, namespace, ticket)?;
                if current.closed_episode_proof() != Some(proof) {
                    return Err("closed episode acknowledgement proof changed".into());
                }
                Ok((!current.closed_episode_acked(), digest(ticket, proof)?))
            },
            |state, (first, ack)| {
                control::with_settlement(state, namespace, &ticket.key, |native| {
                    native.cleanup_complete = true;
                    native.extra.insert(ACK.into(), ack);
                })?;
                Ok(first)
            },
        )
    }
}

#[cfg(unix)]
fn settlement<'a>(
    state: &'a Snapshot,
    namespace: &str,
    ticket: &Ticket,
) -> Result<&'a Settlement, String> {
    let (registration, _) = state
        .locate(namespace, &ticket.key)
        .ok_or("closed episode registration missing")?;
    let current = registration
        .native_settlement
        .as_ref()
        .ok_or("closed episode ticket missing")?;
    current.validate_registration(registration)?;
    if current.ticket != *ticket || state.abandoned(namespace, &ticket.key) {
        return Err("closed episode ticket changed".into());
    }
    Ok(current)
}
