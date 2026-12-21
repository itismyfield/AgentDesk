//! Typed input effects retain the original transport evidence for existing callers.
use std::process::Output;

use super::{HerdrTarget, HostError, HostKey, HostKind, HostMutation, HostRefusal};

#[derive(Clone, Copy, Debug)]
pub enum InputSource {
    Inherited,
    Control,
}

#[derive(Clone, Copy)]
pub(super) enum Target<'a> {
    #[cfg(any(test, feature = "test-support"))]
    Recording(fn(SubmitPayload<'_>) -> Result<Output, String>),
    Herdr(&'a HerdrTarget),
}

/// Only adapters construct tmux authorities; they consume the original identity and owner
/// checks at the original write boundary. A Herdr authority carries its pinned execution gate.
pub struct AuthorizedHostTarget<'a> {
    pub(super) target: Target<'a>,
    pub(super) source: InputSource,
}

impl<'a> AuthorizedHostTarget<'a> {
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn recording(send: fn(SubmitPayload<'_>) -> Result<Output, String>) -> Self {
        Self {
            target: Target::Recording(send),
            source: InputSource::Inherited,
        }
    }

    pub(crate) fn plan_paste<'b>(&self, buffer: &'b str, text: &'b str) -> SubmitPayload<'b> {
        match self.target {
            Target::Herdr(_) => SubmitPayload::BracketedText(text),
            _ => SubmitPayload::Paste {
                buffer,
                delete: true,
            },
        }
    }

    pub(crate) fn submit_plan(&self, payload: SubmitPayload<'_>) -> Result<Output, String> {
        let authority = Self {
            target: self.target,
            source: self.source,
        };
        match self.target {
            #[cfg(any(test, feature = "test-support"))]
            Target::Recording(send) => send(payload),
            Target::Herdr(target) if matches!(payload, SubmitPayload::LoadText { .. }) => {
                target.discard_pin();
                SubmitOutcome::herdr_written(Ok(HostMutation::Confirmed))
            }
            Target::Herdr(_) => SubmitOutcome::herdr_written(
                super::host_for(HostKind::Herdr)
                    .submit(authority, payload)
                    .into_herdr(),
            ),
        }
    }

    pub(crate) fn herdr(target: &'a HerdrTarget) -> Self {
        Self {
            target: Target::Herdr(target),
            source: InputSource::Inherited,
        }
    }
}

pub(crate) const HERDR_UNSENT: &str = "herdr input not sent";

pub enum SubmitPayload<'a> {
    Literal(&'a str),
    BracketedText(&'a str),
    LoadText {
        buffer: &'a str,
        text: &'a str,
    },
    Paste {
        buffer: &'a str,
        delete: bool,
    },
    Keys(&'a [HostKey]),
    KeyNames(&'a [&'a str]),
}
enum Evidence {
    Output(Result<Output, String>),
    Herdr(Result<HostMutation, HostError>),
}

pub struct SubmitOutcome {
    pub(crate) mutation: HostMutation,
    evidence: Evidence,
}

fn uncertain(detail: impl Into<String>) -> HostMutation {
    HostMutation::Indeterminate(detail.into())
}

impl SubmitOutcome {
    pub(crate) fn herdr_written(result: Result<HostMutation, HostError>) -> Result<Output, String> {
        match result {
            Ok(HostMutation::Confirmed) => Ok(Output {
                status: Default::default(),
                stdout: Vec::new(),
                stderr: Vec::new(),
            }),
            Ok(HostMutation::Refused(refusal)) => {
                Err(format!("{HERDR_UNSENT}: refused {refusal:?}"))
            }
            Ok(HostMutation::Indeterminate(detail)) => {
                Err(format!("herdr input may have landed: {detail}"))
            }
            Err(HostError::Transport(error)) => Err(format!("{HERDR_UNSENT}: {error}")),
            Err(error) => Err(format!("herdr input failed: {error:?}")),
        }
    }

    pub(super) fn refused(message: &str) -> Self {
        Self {
            mutation: HostMutation::Refused(HostRefusal::Precondition(message.into())),
            evidence: Evidence::Output(Err(message.into())),
        }
    }

    fn herdr(result: Result<HostMutation, HostError>) -> Self {
        let mutation = match &result {
            Ok(mutation) => mutation.clone(),
            Err(error) => uncertain(format!("{error:?}")),
        };
        Self {
            mutation,
            evidence: Evidence::Herdr(result),
        }
    }

    pub fn into_output(self) -> Result<Output, String> {
        match self.evidence {
            Evidence::Output(output) => output,
            _ => Err("host submit evidence does not contain command output".into()),
        }
    }

    pub(crate) fn into_herdr(self) -> Result<HostMutation, HostError> {
        match self.evidence {
            Evidence::Herdr(result) => result,
            _ => Err(HostError::Protocol(
                "host submit evidence is not Herdr".into(),
            )),
        }
    }


}

pub(super) fn submit(
    kind: HostKind,
    target: AuthorizedHostTarget<'_>,
    payload: SubmitPayload<'_>,
) -> SubmitOutcome {
    let source = target.source;
    let owner = crate::services::claude_tui::owner_input::original_identity();
    let result = match target.target {
        Target::Herdr(target) if kind == HostKind::Herdr => SubmitOutcome::herdr(match payload {
            SubmitPayload::Literal(text) => target.send_text(text),
            SubmitPayload::BracketedText(text) => target.send_paste(text),
            SubmitPayload::Keys(keys) => target.send_keys(keys),
            _ => Ok(HostMutation::Refused(HostRefusal::Precondition(
                "unsupported Herdr submit payload".into(),
            ))),
        }),
        _ => SubmitOutcome::refused("host submit target kind mismatch"),
    };
    tracing::debug!(?source, ?owner, mutation = ?result.mutation, "host input effect");
    result
}
