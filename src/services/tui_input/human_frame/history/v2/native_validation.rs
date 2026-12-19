//! Native registration identity and transcript validation.
use super::*;

impl Source {
    pub fn validate(&self, key: &Value) -> Result<(), String> {
        let meta = std::fs::metadata(&self.transcript).map_err(|e| e.to_string())?;
        if !same_file_at_path(file_id(&meta), self.file) || meta.len() < self.offset {
            return Err("source execution/file identity mismatch".into());
        }
        self.validate_stored_identity(key)
    }

    pub fn validate_stored_identity(&self, key: &Value) -> Result<(), String> {
        let attempt = &key["attempt"];
        let expected = &attempt["source"];
        if attempt["provider"] != self.provider
            || attempt["target"] != self.target
            || self.session_id.is_empty()
            || self.file == [0, 0]
            || self.target["execution_nonce"]
                .as_str()
                .is_none_or(str::is_empty)
        {
            return Err("source execution/file identity mismatch".into());
        }
        let matches = match expected["kind"].as_str() {
            Some("existing") => {
                expected["session_id"] == self.session_id
                    && expected["transcript"] == self.transcript.display().to_string()
                    && expected["file"] == json!(self.file)
                    && expected["offset"] == self.offset
            }
            Some("pre_source") => [
                (&expected["expected_session_id"], json!(self.session_id)),
                (&expected["expected_transcript"], json!(self.transcript)),
                (
                    &expected["binding_watermark"],
                    json!(self.binding_watermark),
                ),
            ]
            .iter()
            .all(|(wanted, actual)| wanted.is_null() || *wanted == actual),
            _ => false,
        };
        matches
            .then_some(())
            .ok_or_else(|| "source expectation mismatch".into())
    }
}

impl Settlement {
    /// Reads the snapshot alone unless a barrier is stored, which stats its transcript;
    /// `read_stamp` keeps the result on that.
    pub(in super::super) fn validate(&self, registration: &Registration) -> Result<(), String> {
        self.validate_registration(registration)?;
        #[cfg(unix)]
        self.barrier(&registration.namespace)?;
        Ok(())
    }

    pub(super) fn validate_registration(&self, registration: &Registration) -> Result<(), String> {
        let ticket = &self.ticket;
        if ticket.key != registration.key
            || ticket.source != registration.source
            || ticket.channel_id == 0
            || ticket.owning_episode.as_ref().is_some_and(|episode| {
                episode.user_message_id == 0
                    || episode.turn_nonce.is_empty()
                    || ticket.key["identity"]["primary"] != episode.user_message_id
            })
            || self
                .outcome
                .as_ref()
                .is_some_and(|outcome| !outcome.valid())
        {
            return Err("native input ticket does not match registration".into());
        }
        #[cfg(unix)]
        self.validate_closed_episode(&registration.namespace)?;
        Ok(())
    }
}
