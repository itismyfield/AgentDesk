use crate::domain::retry_wait::RetryCause;
use crate::services::turn_orchestrator::queued_head::v2::BeforeEffect;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    SessionSwitch,
    RestartRecovery,
    Uploads,
    Dialog,
    Modal,
    WriterBusy,
    PhysicalWriterBusy,
    SourceAuthorityBusy,
    FrontChanged,
    TurnChanged,
    TurnUnknown,
    PaneMoved,
    OwnerRefused,
    PaneUnavailable,
    TranscriptUnavailable,
    ComposerUnread,
    DraftUnproven,
    NotBusy,
    NotSteerable,
    CopyMode,
    BufferUnavailable,
    LedgerUnavailable,
    PriorPending,
    IdleUnobserved,
    CustodyRetry,
    StartWaiting,
    WriterBoot,
    TurnMode,
    RemotePlacement,
    ProviderUnsupported,
    BootstrapWaiting,
    InvalidPrompt,
    OutputNotReady,
    DeadBoundReobserve,
    DeadBoundRetry,
    PendingUnplaced,
    PendingUnstarted,
    PendingUnproven,
    OwnLaunchTimeout,
    StartFailed,
    TargetChanged,
    RootRecoveryHeld,
    ClaudeHandoffHeld,
    EffortContinuationBarrier,
    HandoffNotReady,
    DecisionClosed,
    DecisionNotApproved,
    DecisionStoreUnavailable,
    FrameMismatch,
    LaunchNotOwned,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    BeforeKey(Cause),
    BeforeContent,
    Unknown,
}

impl Refusal {
    pub fn no_key(self) -> bool {
        matches!(self, Self::BeforeKey(_))
    }

    pub fn surely_unsent(self) -> bool {
        matches!(self, Self::BeforeKey(_) | Self::BeforeContent)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct NoKey {
    cause: Cause,
    detail: String,
}

impl NoKey {
    pub(super) fn physical_writer_busy() -> Self {
        Self::new(
            Cause::PhysicalWriterBusy,
            String::from(BeforeEffect::WriterBusy),
        )
    }

    pub fn new(cause: Cause, detail: impl Into<String>) -> Self {
        Self {
            cause,
            detail: detail.into(),
        }
    }

    pub fn as_str(&self) -> &str {
        &self.detail
    }
}

impl From<String> for NoKey {
    fn from(detail: String) -> Self {
        Self::new(Cause::Other, detail)
    }
}

impl From<&str> for NoKey {
    fn from(detail: &str) -> Self {
        Self::new(Cause::Other, detail)
    }
}

impl std::fmt::Display for NoKey {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.detail, fmt)
    }
}

impl std::fmt::Debug for NoKey {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.detail, fmt)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Failure {
    proof: Refusal,
    wire: String,
}

impl From<&RetryCause> for Cause {
    fn from(wait: &RetryCause) -> Self {
        match wait {
            RetryCause::PendingUnplaced { .. } => Self::PendingUnplaced,
            RetryCause::PendingUnstarted { .. } => Self::PendingUnstarted,
            RetryCause::PendingUnproven { .. } => Self::PendingUnproven,
            RetryCause::OwnLaunchTimeout { .. } => Self::OwnLaunchTimeout,
            RetryCause::RootRecoveryHeld => Self::RootRecoveryHeld,
            RetryCause::IdleUnobserved => Self::IdleUnobserved,
        }
    }
}

impl Failure {
    pub fn invalid_prompt(error: String) -> Self {
        Self::veto(NoKey::new(
            Cause::InvalidPrompt,
            format!("invalid_prompt: {error}"),
        ))
    }

    pub fn launch_not_owned() -> Self {
        Self::veto(NoKey::new(Cause::LaunchNotOwned, "launch_not_owned"))
    }

    pub fn start_failed() -> Self {
        Self::veto(NoKey::new(Cause::StartFailed, "owner_start_failed"))
    }

    pub fn output_not_ready() -> Self {
        Self::veto(NoKey::new(Cause::OutputNotReady, "output_not_ready"))
    }

    pub fn dead_bound_recovery(reason: &str) -> Self {
        Self::veto(NoKey::new(Cause::DeadBoundReobserve, reason))
    }

    pub fn before_key(detail: impl Into<NoKey>) -> Self {
        let detail = detail.into();
        if detail.as_str().strip_prefix("NotSent(\"").is_some() {
            return Self {
                proof: Refusal::BeforeKey(detail.cause),
                wire: detail.detail,
            };
        }
        Self::veto(detail)
    }

    pub(in crate::services::discord) fn before_effect(refusal: BeforeEffect) -> Self {
        let cause = match &refusal {
            BeforeEffect::FrontChanged => Cause::FrontChanged,
            BeforeEffect::EffortContinuationBarrier => Cause::EffortContinuationBarrier,
            BeforeEffect::HandoffNotReady => Cause::HandoffNotReady,
            BeforeEffect::WriterBusy => return Self::veto(NoKey::physical_writer_busy()),
            BeforeEffect::Other(_) => Cause::Other,
        };
        Self::before_key(NoKey::new(cause, String::from(refusal)))
    }

    pub fn veto(detail: NoKey) -> Self {
        Self {
            proof: Refusal::BeforeKey(detail.cause),
            wire: format!("NotSent({detail:?})"),
        }
    }

    pub fn failed(detail: String) -> Self {
        Self {
            proof: Refusal::BeforeContent,
            wire: format!("Failed({detail:?})"),
        }
    }

    pub fn proof(&self) -> Refusal {
        self.proof
    }

    pub fn as_str(&self) -> &str {
        &self.wire
    }
}

impl From<BeforeEffect> for Failure {
    fn from(refusal: BeforeEffect) -> Self {
        Self::before_effect(refusal)
    }
}

impl From<String> for Failure {
    fn from(wire: String) -> Self {
        Self {
            proof: Refusal::Unknown,
            wire,
        }
    }
}

impl From<&str> for Failure {
    fn from(wire: &str) -> Self {
        wire.to_owned().into()
    }
}

impl From<Failure> for String {
    fn from(failure: Failure) -> Self {
        failure.wire
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.wire, fmt)
    }
}

impl std::fmt::Debug for Failure {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.wire, fmt)
    }
}

pub type Attempt = Result<(), Failure>;
