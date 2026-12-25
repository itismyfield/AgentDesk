//! Typed input effects retain the original transport evidence for existing callers.
use std::process::Output;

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
    pub(crate) fn submit_plan(&self, payload: SubmitPayload<'_>) -> Result<Output, String> {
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

pub(crate) const HERDR_UNSENT: &str = "herdr input not sent";

pub enum SubmitPayload<'a> {
    Literal(&'a str),
    BracketedText(&'a str),
    LoadText,
    Keys(&'a [HostKey]),
}

pub(crate) fn herdr_written(result: Result<HostMutation, HostError>) -> Result<Output, String> {
    match result {
        Ok(HostMutation::Confirmed) => Ok(Output {
            status: Default::default(),
            stdout: Vec::new(),
            stderr: Vec::new(),
        }),
        Ok(HostMutation::Refused(refusal)) => Err(format!("{HERDR_UNSENT}: refused {refusal:?}")),
        Ok(HostMutation::Indeterminate(detail)) => {
            Err(format!("herdr input may have landed: {detail}"))
        }
        Err(HostError::Transport(error)) => Err(format!("{HERDR_UNSENT}: {error}")),
        Err(error) => Err(format!("herdr input failed: {error:?}")),
    }
}
