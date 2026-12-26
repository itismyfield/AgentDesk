//! Typed input effects retain the original transport evidence for existing callers.
use super::{HerdrTarget, HostError, HostKey, HostMutation};

#[derive(Clone, Copy, Debug)]
pub enum InputSource {
    Inherited,
    Control,
}

pub struct AuthorizedHostTarget<'a> {
    pub(super) target: &'a HerdrTarget,
    pub(super) source: InputSource,
}

impl<'a> AuthorizedHostTarget<'a> {
    pub(crate) fn submit_plan(&self, payload: SubmitPayload<'_>) -> Result<(), SendFailure> {
        let owner = crate::services::claude_tui::owner_input::original_identity();
        let result = match payload {
            SubmitPayload::Literal(text) => self.target.send_text(text),
            SubmitPayload::BracketedText(text) => self.target.send_paste(text),
            SubmitPayload::Keys(keys) => self.target.send_keys(keys),
            SubmitPayload::LoadText => {
                self.target.discard_pin();
                Ok(HostMutation::Confirmed)
            }
        };
        tracing::debug!(source = ?self.source, ?owner, ?result, "host input effect");
        herdr_written(result)
    }

    pub(crate) fn herdr(target: &'a HerdrTarget) -> Self {
        Self {
            target,
            source: InputSource::Inherited,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SendFailure {
    pub(crate) unsent: bool,
    pub(crate) detail: String,
}

impl From<String> for SendFailure {
    fn from(detail: String) -> Self {
        Self {
            unsent: false,
            detail,
        }
    }
}

pub enum SubmitPayload<'a> {
    Literal(&'a str),
    BracketedText(&'a str),
    LoadText,
    Keys(&'a [HostKey]),
}

pub(crate) fn herdr_written(result: Result<HostMutation, HostError>) -> Result<(), SendFailure> {
    let (unsent, detail) = match result {
        Ok(HostMutation::Confirmed) => return Ok(()),
        Ok(HostMutation::Refused(refusal)) => {
            (true, format!("herdr input not sent: refused {refusal:?}"))
        }
        Ok(HostMutation::Indeterminate(detail)) => {
            (false, format!("herdr input may have landed: {detail}"))
        }
        Err(HostError::Transport(error)) => (true, format!("herdr input not sent: {error}")),
        Err(error) => (false, format!("herdr input failed: {error:?}")),
    };
    Err(SendFailure { unsent, detail })
}
