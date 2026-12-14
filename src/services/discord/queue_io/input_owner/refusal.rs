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
    BootstrapWaiting,
    InvalidPrompt,
    Other,
}

impl Cause {
    pub(super) fn decode_detail(reason: &str) -> Self {
        let (code, detail) = reason.split_once(": ").unwrap_or((reason, ""));
        match code {
            "session_transition" | "session_transition_busy" => Self::SessionSwitch,
            "restart_recovery" => Self::RestartRecovery,
            "upload_materialization" | "upload_materialization_failed" => Self::Uploads,
            "Waits(Modal)" => Self::Dialog,
            "input_target_refused" if detail == "Waits(Modal)" => Self::Dialog,
            "Modal" | "modal" => Self::Modal,
            "LockContended" | "physical writer busy" => Self::WriterBusy,
            "front_not_granted" | "owner_front_not_admitted" => Self::FrontChanged,
            "TurnChanged" => Self::TurnChanged,
            "TurnUnknown" => Self::TurnUnknown,
            "pane_moved" => Self::PaneMoved,
            "owner_refused" => Self::OwnerRefused,
            "PaneUnavailable"
            | "pane_unobserved"
            | "busy_turn_unobserved"
            | "busy_target_identity_unavailable"
            | "cold pane source unavailable"
            | "cold pane execution unavailable"
            | "discord_unavailable"
            | "cold_pane_unobserved" => Self::PaneUnavailable,
            "TranscriptUnavailable" => Self::TranscriptUnavailable,
            "busy_turn" if detail == "transcript unavailable" => Self::TranscriptUnavailable,
            "ComposerUnread" | "ScreenUnread" => Self::ComposerUnread,
            "DraftNavigationUnproven"
            | "DraftSelectionUnproven"
            | "DraftCommandUnproven"
            | "DraftPasteTransformUnproven"
            | "DraftPlaceholderUnproven"
            | "DraftNotFullyVisible"
            | "DraftImagePositionUnproven" => Self::DraftUnproven,
            "NotBusy" => Self::NotBusy,
            "NotSteerable" => Self::NotSteerable,
            "CopyMode" => Self::CopyMode,
            "LoadFailed" => Self::BufferUnavailable,
            "LedgerFull" => Self::LedgerUnavailable,
            "AmbiguousIdenticalPending" => Self::PriorPending,
            "idle_unobserved" => Self::IdleUnobserved,
            "intake_transient_held" => Self::CustodyRetry,
            "synthetic_waits_idle" => Self::StartWaiting,
            "herdr_bootstrap_waits" => Self::BootstrapWaiting,
            "invalid_prompt" => Self::InvalidPrompt,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    BeforeKey(Cause),
    BeforeContent,
    Unknown,
}

impl Refusal {
    pub fn decode_wire(wire: &str) -> Self {
        let Some((tag, payload)) = wire.split_once('(') else {
            return Self::Unknown;
        };
        if !matches!(tag, "NotSent" | "Failed") || payload.as_bytes().first() != Some(&b'"') {
            return Self::Unknown;
        }
        let mut decoded = serde_json::Deserializer::from_str(payload).into_iter::<String>();
        let Some(Ok(detail)) = decoded.next() else {
            return Self::Unknown;
        };
        if payload.get(decoded.byte_offset()..) != Some(")") {
            return if tag == "NotSent"
                && crate::domain::retry_wait::RetryCause::from_refusal(wire).is_some()
            {
                Self::BeforeKey(Cause::Other)
            } else {
                Self::Unknown
            };
        }
        match tag {
            "NotSent" => Self::BeforeKey(Cause::decode_detail(&detail)),
            "Failed" => Self::BeforeContent,
            _ => Self::Unknown,
        }
    }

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
        Self::new(Cause::decode_detail(&detail), detail)
    }
}

impl From<&str> for NoKey {
    fn from(detail: &str) -> Self {
        Self::new(Cause::decode_detail(detail), detail)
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
    pub fn legacy(wire: String) -> Self {
        Self {
            proof: Refusal::decode_wire(&wire),
            wire,
        }
    }

    pub fn before_key(detail: impl Into<String>) -> Self {
        let detail = detail.into();
        let proof = Refusal::decode_wire(&detail);
        if proof.no_key() {
            return Self {
                proof,
                wire: detail,
            };
        }
        Self::veto(detail.into())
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
