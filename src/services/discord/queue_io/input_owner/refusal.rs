#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    SessionSwitch,
    RestartRecovery,
    Uploads,
    Dialog,
    Modal,
    WriterBusy,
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
    pub fn output_not_ready(reason: &str) -> Self {
        Self::before_key(reason)
    }

    pub fn dead_bound_recovery(reason: String) -> Self {
        Self::before_key(reason)
    }

    pub fn before_key(detail: impl Into<String>) -> Self {
        let detail = detail.into();
        if detail.strip_prefix("NotSent(\"").is_some() {
            return Self {
                proof: Refusal::BeforeKey(Cause::Other),
                wire: detail,
            };
        }
        Self::veto(NoKey::new(Cause::Other, detail))
    }

    #[cfg(unix)]
    pub(super) fn before_effect(refusal: crate::domain::retry_wait::BeforeEffect) -> Self {
        use crate::domain::retry_wait::BeforeEffect;
        match refusal {
            BeforeEffect::FrontChanged => {
                Self::veto(NoKey::new(Cause::FrontChanged, "front_not_granted"))
            }
            BeforeEffect::WriterBusy => {
                Self::veto(NoKey::new(Cause::WriterBusy, "physical writer busy"))
            }
            BeforeEffect::Other(detail) => Self::before_key(detail),
        }
    }

    pub fn veto(detail: NoKey) -> Self {
        Self {
            proof: Refusal::BeforeKey(detail.cause),
            wire: format!("NotSent({detail:?})"),
        }
    }

    #[cfg(unix)]
    pub(super) fn failed(detail: String) -> Self {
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
