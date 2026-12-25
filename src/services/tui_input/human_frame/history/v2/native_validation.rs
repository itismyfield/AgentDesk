//! Native registration identity and transcript validation.
use super::*;

impl Source {
    pub fn validate(&self, key: &Key) -> Result<(), String> {
        let meta = crate::services::tui_o::shadow::capture::stat::path(&self.transcript)
            .map_err(|e| e.to_string())?;
        if !same_file_at_path(file_id(&meta), self.file) || meta.len() < self.offset {
            return Err("source execution/file identity mismatch".into());
        }
        self.validate_stored_identity(key)
    }

    pub fn validate_stored_identity(&self, key: &Key) -> Result<(), String> {
        if key.provider() != Some(self.provider.as_str())
            || !key.targets(&self.target)
            || self.session_id.is_empty()
            || self.file == [0, 0]
            || self.target["execution_nonce"]
                .as_str()
                .is_none_or(str::is_empty)
        {
            return Err("source execution/file identity mismatch".into());
        }
        let matches = key.expected().is_some_and(|expected| match expected {
            Expected::Existing {
                session_id,
                transcript,
                file,
                offset,
            } => {
                session_id == self.session_id
                    && transcript == self.transcript.display().to_string()
                    && file == self.file
                    && offset == self.offset
            }
            Expected::PreSource {
                session_id,
                transcript,
                binding_watermark,
            } => {
                session_id.is_none_or(|wanted| wanted == self.session_id)
                    && transcript.is_none_or(|wanted| self.transcript.to_str() == Some(wanted))
                    && binding_watermark
                        .is_none_or(|wanted| self.binding_watermark.as_deref() == Some(wanted))
            }
        });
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
                    || ticket.key.primary() != Some(episode.user_message_id)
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
