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
    PendingRetry(std::mem::Discriminant<crate::domain::retry_wait::RetryCause>),
    TargetChanged,
    RootRecoveryHeld,
    ClaudeHandoffHeld,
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

impl Failure {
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

    pub fn before_effect(
        refusal: crate::services::turn_orchestrator::queued_head::v2::BeforeEffect,
    ) -> Self {
        use crate::services::turn_orchestrator::queued_head::v2::BeforeEffect;
        match refusal {
            BeforeEffect::FrontChanged => {
                Self::veto(NoKey::new(Cause::FrontChanged, "front_not_granted"))
            }
            BeforeEffect::WriterBusy => Self::veto(NoKey::new(
                Cause::PhysicalWriterBusy,
                "physical writer busy",
            )),
            BeforeEffect::Other(detail) => Self::before_key(detail),
        }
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
