use std::fmt;

use crate::services::turn_orchestrator::queued_head::v2_types::refusal as engine;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Unknown,
    Unsent,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag {
    Unknown,
    Engine(engine::Refusal),
    #[cfg(unix)]
    BusySource(crate::services::claude_tui::host_input::busy::HeldReason),
    #[cfg(unix)]
    Claude(crate::services::claude_tui::busy_inject::Veto),
    #[cfg(unix)]
    ClaudeHost(crate::services::claude_tui::host_input::InputRefusal),
    #[cfg(unix)]
    Codex(crate::services::codex_tui::busy_inject::Veto),
    OwnerRefused,
    TargetChanged,
    PaneMoved,
    OwnerChange,
    PaneUnobserved,
    BusyTurnUnobserved,
    IdleUnobserved,
    SourceBindingUnavailable,
    ScreenMissing,
    ScreenContention,
    Modal,
    Dialog,
    SessionTransition,
    RestartRecovery,
    UploadMaterialization,
    WriterBoot,
    TransientIntake,
    TurnModeAwaited,
    StartWaits,
    BootstrapWaits,
    RootRecoveryHeld,
    PendingWait,
    RecoveryRefused,
    HandoffHeld,
    OwnerStartFailed,
    LaunchNotOwned,
    DecisionClosed,
    DecisionNotApproved,
    DecisionStoreUnavailable,
    InvalidPrompt,
    FrameMismatch,
    EffectPanicked,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputRefusal {
    kind: Kind,
    tag: Tag,
    diagnostic: String,
}

impl InputRefusal {
    pub fn unknown(diagnostic: impl Into<String>) -> Self {
        Self::classified(Kind::Unknown, Tag::Unknown, diagnostic)
    }

    pub fn not_sent(tag: Tag, diagnostic: impl Into<String>) -> Self {
        Self::classified(Kind::Unsent, tag, diagnostic)
    }

    pub fn failed(tag: Tag, diagnostic: impl Into<String>) -> Self {
        Self::classified(Kind::Failed, tag, diagnostic)
    }

    pub fn classified(kind: Kind, tag: Tag, diagnostic: impl Into<String>) -> Self {
        Self {
            kind,
            tag,
            diagnostic: diagnostic.into(),
        }
    }

    pub fn with_kind(mut self, kind: Kind) -> Self {
        self.kind = kind;
        self
    }

    pub fn front_not_granted() -> Self {
        engine::OwnerError::Refused(engine::Refusal {
            kind: engine::Kind::Unsent,
            tag: engine::Tag::FrontNotGranted,
            hold: Some(engine::Hold::OwnerChange),
        })
        .into()
    }

    pub fn invalid_prompt(diagnostic: String) -> Self {
        Self::not_sent(Tag::InvalidPrompt, format!("invalid_prompt: {diagnostic}"))
    }

    pub fn from_admission(error: Box<dyn std::error::Error + Send + Sync>) -> Self {
        match error.downcast::<Self>() {
            Ok(refusal) => *refusal,
            Err(error) => Self::unknown(error.to_string()),
        }
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    pub fn tag(&self) -> Tag {
        self.tag
    }

    pub fn no_content(&self) -> bool {
        match self.kind {
            Kind::Unsent | Kind::Failed => true,
            Kind::Unknown => false,
        }
    }

    pub fn diagnostic(&self) -> &str {
        &self.diagnostic
    }

    pub fn into_diagnostic(self) -> String {
        self.diagnostic
    }

    #[cfg(unix)]
    pub fn hold(&self) -> Option<super::ingress::Hold> {
        use super::ingress::Hold;
        if self.kind != Kind::Unsent {
            return None;
        }
        Some(match self.tag {
            Tag::SessionTransition => Hold::SessionSwitch,
            Tag::RestartRecovery => Hold::RestartRecovery,
            Tag::UploadMaterialization => Hold::Uploads,
            Tag::IdleUnobserved
            | Tag::SourceBindingUnavailable
            | Tag::PaneUnobserved
            | Tag::BusyTurnUnobserved
            | Tag::ScreenMissing => Hold::ScreenMissing,
            Tag::Modal => Hold::Modal,
            Tag::Dialog => Hold::Dialog,
            Tag::ScreenContention => Hold::ScreenContention,
            Tag::OwnerChange | Tag::PaneMoved | Tag::OwnerRefused | Tag::TurnModeAwaited => {
                Hold::OwnerChange
            }
            Tag::Engine(refusal) => match refusal.hold {
                Some(engine::Hold::OwnerChange) => Hold::OwnerChange,
                Some(engine::Hold::ScreenContention) => Hold::ScreenContention,
                None => return None,
            },
            Tag::BusySource(source) => {
                use crate::services::claude_tui::host_input::busy::HeldReason::*;
                match source {
                    HostUnavailable | ExecutionDead | PaneUnproven | SourceAuthorityBusy
                    | SourceMissing | SourceChanged => Hold::ScreenMissing,
                    OutputNotReady => return None,
                }
            }
            Tag::Claude(veto) => {
                use crate::services::claude_tui::busy_inject::Veto::*;
                match veto {
                    Modal => Hold::Modal,
                    LockContended => Hold::ScreenContention,
                    PaneUnavailable | NotBusy | TranscriptUnavailable | LoadFailed | CopyMode => {
                        Hold::ScreenMissing
                    }
                    InvalidInput => return None,
                }
            }
            Tag::Codex(veto) => {
                use crate::services::codex_tui::busy_inject::Veto::*;
                match veto {
                    Modal => Hold::Modal,
                    LockContended => Hold::ScreenContention,
                    TurnUnknown | TurnChanged => Hold::OwnerChange,
                    PaneUnavailable
                    | ComposerUnread
                    | DraftNavigationUnproven
                    | DraftSelectionUnproven
                    | DraftCommandUnproven
                    | DraftPasteTransformUnproven
                    | DraftPlaceholderUnproven
                    | DraftNotFullyVisible
                    | DraftImagePositionUnproven
                    | NotSteerable
                    | NotBusy
                    | TranscriptUnavailable
                    | LoadFailed
                    | LedgerFull
                    | AmbiguousIdenticalPending => Hold::ScreenMissing,
                    InvalidInput => return None,
                }
            }
            Tag::ClaudeHost(refusal) => {
                use crate::services::claude_tui::{
                    host_input::InputRefusal as Host, readiness::WaitCause,
                };
                use crate::services::tui_input::submission::Refusal as Composer;
                match refusal {
                    Host::Waits(WaitCause::Modal) => Hold::Dialog,
                    Host::Waits(
                        WaitCause::NoSource
                        | WaitCause::Observed
                        | WaitCause::SourceMoved
                        | WaitCause::StampRace
                        | WaitCause::Running
                        | WaitCause::Fenced
                        | WaitCause::Pending
                        | WaitCause::Compact
                        | WaitCause::OwnTurn,
                    )
                    | Host::Composer(
                        Composer::InvalidPrompt
                        | Composer::UnpredictableRender
                        | Composer::NotReady
                        | Composer::GeometryChanged
                        | Composer::SubmissionFence
                        | Composer::Confirmation,
                    )
                    | Host::Unsupported(_)
                    | Host::Unknown
                    | Host::Unproven(_)
                    | Host::Conflict
                    | Host::IdentityMismatch
                    | Host::Herdr(_) => return None,
                    Host::Composer(Composer::CaptureUnavailable | Composer::OwnDraft) => {
                        Hold::ScreenMissing
                    }
                    Host::Composer(Composer::WriterContended) => return None,
                }
            }
            Tag::Unknown
            | Tag::WriterBoot
            | Tag::TransientIntake
            | Tag::TargetChanged
            | Tag::StartWaits
            | Tag::BootstrapWaits
            | Tag::RootRecoveryHeld
            | Tag::PendingWait
            | Tag::RecoveryRefused
            | Tag::HandoffHeld
            | Tag::OwnerStartFailed
            | Tag::LaunchNotOwned
            | Tag::DecisionClosed
            | Tag::DecisionNotApproved
            | Tag::DecisionStoreUnavailable
            | Tag::InvalidPrompt
            | Tag::FrameMismatch
            | Tag::EffectPanicked => return None,
        })
    }
}

impl From<engine::OwnerError> for InputRefusal {
    fn from(error: engine::OwnerError) -> Self {
        match error {
            engine::OwnerError::Operation(error) => Self::unknown(error),
            engine::OwnerError::Refused(refusal) => {
                let kind = match refusal.kind {
                    engine::Kind::Unsent => Kind::Unsent,
                    engine::Kind::Failed => Kind::Failed,
                };
                Self::classified(kind, Tag::Engine(refusal), refusal.tag.as_str())
            }
        }
    }
}

impl From<String> for InputRefusal {
    fn from(diagnostic: String) -> Self {
        Self::unknown(diagnostic)
    }
}

impl From<&str> for InputRefusal {
    fn from(diagnostic: &str) -> Self {
        Self::unknown(diagnostic)
    }
}

impl From<InputRefusal> for String {
    fn from(refusal: InputRefusal) -> Self {
        match refusal.kind {
            Kind::Unknown => refusal.diagnostic,
            Kind::Unsent | Kind::Failed => refusal.to_string(),
        }
    }
}

impl fmt::Display for InputRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            Kind::Unknown => f.write_str(&self.diagnostic),
            Kind::Unsent
                if matches!(
                    self.tag,
                    Tag::PendingWait
                        | Tag::TransientIntake
                        | Tag::WriterBoot
                        | Tag::TurnModeAwaited
                ) =>
            {
                f.write_str(&self.diagnostic)
            }
            Kind::Unsent => write!(f, "NotSent({:?})", self.diagnostic),
            Kind::Failed => write!(f, "Failed({:?})", self.diagnostic),
        }
    }
}

impl std::error::Error for InputRefusal {}
