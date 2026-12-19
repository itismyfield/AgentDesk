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

#[cfg(all(unix, any(test, feature = "test-support")))]
impl Registry {
    pub fn ack_closed_episode_for_tests(
        &self,
        namespace: &str,
        ticket: &Ticket,
        proof: Value,
    ) -> Result<(), String> {
        self.fixture_registration(namespace, &ticket.key, |registration| {
            let saved = (registration.native_settlement.as_mut()).ok_or("fixture missing")?;
            let ack = digest(&saved.ticket, &proof)?;
            saved.extra.insert(PROOF.into(), proof);
            saved.extra.insert(ACK.into(), ack);
            saved.cleanup_complete = true;
            saved.validate_closed_episode(namespace)
        })
    }
}

fn digest(ticket: &Ticket, proof: &Value) -> Result<Value, String> {
    serde_json::to_vec(&(ticket, proof))
        .map(|bytes| Value::String(blake3::hash(&bytes).to_hex().to_string()))
        .map_err(|e| e.to_string())
}
