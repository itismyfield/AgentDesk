#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    OwnerChange,
    ScreenContention,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Unsent,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag {
    EffortContinuationBarrier,
    HandoffNotReady,
    FrontNotGranted,
    PhysicalWriterBusy,
}

impl Tag {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EffortContinuationBarrier => "effort_continuation_barrier",
            Self::HandoffNotReady => "handoff_not_ready",
            Self::FrontNotGranted => "front_not_granted",
            Self::PhysicalWriterBusy => "physical writer busy",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub hold: Option<Hold>,
    pub kind: Kind,
    pub tag: Tag,
}

impl Refusal {
    pub(in crate::services::turn_orchestrator::queued_head) const fn unsent(tag: Tag) -> Self {
        let hold = match tag {
            Tag::EffortContinuationBarrier | Tag::HandoffNotReady => None,
            Tag::FrontNotGranted => Some(Hold::OwnerChange),
            Tag::PhysicalWriterBusy => Some(Hold::ScreenContention),
        };
        Self {
            hold,
            kind: Kind::Unsent,
            tag,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum OwnerError {
    Refused(Refusal),
    Operation(String),
}

impl From<String> for OwnerError {
    fn from(error: String) -> Self {
        Self::Operation(error)
    }
}

impl From<&str> for OwnerError {
    fn from(error: &str) -> Self {
        Self::Operation(error.to_owned())
    }
}

impl From<Refusal> for OwnerError {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

impl From<OwnerError> for String {
    fn from(error: OwnerError) -> Self {
        match error {
            OwnerError::Operation(diagnostic) => diagnostic,
            OwnerError::Refused(refusal) => {
                let label = match refusal.kind {
                    Kind::Unsent => "NotSent",
                    Kind::Failed => "Failed",
                };
                format!("{label}({:?})", refusal.tag.as_str())
            }
        }
    }
}
