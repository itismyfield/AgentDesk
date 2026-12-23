//! What one failed call to a session core proves about its effect.

use super::model::{
    CreateError, HostError, HostMutation, HostRefusal, InterruptOutcome, TerminateOutcome,
};

#[derive(Debug)]
pub(super) enum CallFailure {
    NotSent(String),
    Refused(HostRefusal),
    Unknown(String),
}

impl CallFailure {
    pub(super) fn mutation(self) -> Result<HostMutation, HostError> {
        match self {
            Self::NotSent(why) => Err(HostError::Transport(why)),
            Self::Refused(why) => Ok(HostMutation::Refused(why)),
            Self::Unknown(why) => Ok(HostMutation::Indeterminate(why)),
        }
    }

    pub(super) fn interrupt(self) -> Result<InterruptOutcome, HostError> {
        match self {
            Self::NotSent(why) => Err(HostError::Transport(why)),
            Self::Refused(HostRefusal::TargetMissing) => Ok(InterruptOutcome::Exited),
            Self::Refused(why) => Ok(InterruptOutcome::Refused(why)),
            Self::Unknown(why) => Ok(InterruptOutcome::Indeterminate(why)),
        }
    }

    pub(super) fn terminate(self) -> Result<TerminateOutcome, HostError> {
        match self {
            Self::NotSent(why) => Err(HostError::Transport(why)),
            Self::Refused(HostRefusal::TargetMissing) => Ok(TerminateOutcome::AlreadyGone),
            Self::Refused(why) => Ok(TerminateOutcome::Refused(why)),
            Self::Unknown(why) => Ok(TerminateOutcome::Indeterminate(why)),
        }
    }
}

impl From<CallFailure> for CreateError {
    fn from(failure: CallFailure) -> Self {
        match failure {
            CallFailure::NotSent(why) => Self::NotSent(HostRefusal::Precondition(why)),
            CallFailure::Refused(why) => Self::NotSent(why),
            CallFailure::Unknown(why) => Self::Indeterminate(why),
        }
    }
}

impl From<CallFailure> for HostError {
    fn from(failure: CallFailure) -> Self {
        match failure {
            CallFailure::NotSent(why) | CallFailure::Unknown(why) => Self::Transport(why),
            CallFailure::Refused(why) => Self::Protocol(format!("{why:?}")),
        }
    }
}

/// A read whose missing target is an answer, not a failure.
pub(super) fn found<T>(read: Result<T, CallFailure>) -> Result<Option<T>, HostError> {
    match read {
        Ok(value) => Ok(Some(value)),
        Err(CallFailure::Refused(HostRefusal::TargetMissing)) => Ok(None),
        Err(failure) => Err(failure.into()),
    }
}
