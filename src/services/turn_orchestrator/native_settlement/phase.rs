use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::AttemptId;

pub type Receipts = BTreeMap<ReceiptKind, Receipt>;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SourceId {
    pub path: String,
    pub ino: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceHandle {
    pub owner: u64,
    pub source: SourceId,
    pub generation: u64,
    pub range: [u64; 2],
    pub ordinal: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frame {
    pub hash: u64,
    pub offset: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ReceiptKind {
    User,
    Command,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Receipt {
    pub source: SourceId,
    pub generation: u64,
    pub kind: ReceiptKind,
    pub row: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Supersession {
    pub by: AttemptId,
    pub receipt: Receipt,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Barrier {
    pub superseded_by: Option<Supersession>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Disposition {
    Executed,
    Withdrawn,
    Transferred,
    Cancelled,
    OperatorReleased,
    Abstained,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub disposition: Disposition,
    pub range: Option<[u64; 2]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Cancelled,
    OperatorReleased,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    BindSource(SourceHandle),
    MarkKeyed,
    MarkNotSent,
    MarkAbandoned,
    RecordReceipt(Receipt),
    RecordBarrier(Barrier),
    CommitOutcome(Outcome),
    CommitControl(Control),
    CommitSuperseded(Supersession),
    CommitAbstain { source_idle: bool },
    AckWithdrawalNotice,
    AckCleanup,
    Retire,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AttemptPhase {
    Planned {
        frame: Frame,
    },
    Bound {
        source: SourceHandle,
        frame: Frame,
    },
    NotSent {
        frame_hash: u64,
    },
    Abandoned {
        frame_hash: u64,
    },
    Keyed {
        source: Option<SourceHandle>,
        frame: Frame,
    },
    Receipted {
        source: SourceHandle,
        frame: Frame,
        receipts: Receipts,
    },
    Barriered {
        source: SourceHandle,
        frame: Frame,
        receipts: Receipts,
        barrier: Barrier,
    },
    OutcomeCommitted {
        source: Option<SourceHandle>,
        receipts: Receipts,
        outcome: Outcome,
        withdrawal_notice_acked: bool,
    },
    CleanupDone {
        source: Option<SourceHandle>,
        receipts: Receipts,
        outcome: Outcome,
    },
    Retired {
        source: Option<SourceHandle>,
        receipts: Receipts,
        disposition: Disposition,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    ImportBlocked,
    CommitPending,
    StaleEpoch,
    UnknownAttempt,
    AttemptExists,
    KeyAlreadyIssued,
    AdmissionHeld,
    OverBudget,
    ForeignSource,
    Unbound,
    InvalidOutcome,
    OutcomeFixed,
    ReceiptConflict,
    BelowFloor,
    SourceLive,
    UnprovenSupersession,
    InputDelivered(String),
    RowOwned(String),
    Contested(String),
    Illegal {
        phase: &'static str,
        command: &'static str,
    },
}

impl Outcome {
    fn valid(&self) -> bool {
        let needs_range = matches!(
            self.disposition,
            Disposition::Executed | Disposition::Withdrawn
        );
        match self.range {
            Some([start, end]) => start < end,
            None => !needs_range,
        }
    }

    fn of(control: Control) -> Self {
        let disposition = match control {
            Control::Cancelled => Disposition::Cancelled,
            Control::OperatorReleased => Disposition::OperatorReleased,
        };
        Self {
            disposition,
            range: None,
        }
    }
}

impl Command {
    fn name(&self) -> &'static str {
        match self {
            Self::BindSource(_) => "BindSource",
            Self::MarkKeyed => "MarkKeyed",
            Self::MarkNotSent => "MarkNotSent",
            Self::MarkAbandoned => "MarkAbandoned",
            Self::RecordReceipt(_) => "RecordReceipt",
            Self::RecordBarrier(_) => "RecordBarrier",
            Self::CommitOutcome(_) => "CommitOutcome",
            Self::CommitControl(_) => "CommitControl",
            Self::CommitSuperseded(_) => "CommitSuperseded",
            Self::CommitAbstain { .. } => "CommitAbstain",
            Self::AckWithdrawalNotice => "AckWithdrawalNotice",
            Self::AckCleanup => "AckCleanup",
            Self::Retire => "Retire",
        }
    }

    fn outcome(&self) -> Option<Outcome> {
        match self {
            Self::CommitOutcome(outcome) => Some(*outcome),
            Self::CommitControl(control) => Some(Outcome::of(*control)),
            Self::CommitSuperseded(_) => Some(Outcome::of(Control::Cancelled)),
            Self::CommitAbstain { .. } => Some(Outcome {
                disposition: Disposition::Abstained,
                range: None,
            }),
            _ => None,
        }
    }
}

impl AttemptPhase {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Planned { .. } => "Planned",
            Self::Bound { .. } => "Bound",
            Self::NotSent { .. } => "NotSent",
            Self::Abandoned { .. } => "Abandoned",
            Self::Keyed { .. } => "Keyed",
            Self::Receipted { .. } => "Receipted",
            Self::Barriered { .. } => "Barriered",
            Self::OutcomeCommitted { .. } => "OutcomeCommitted",
            Self::CleanupDone { .. } => "CleanupDone",
            Self::Retired { .. } => "Retired",
        }
    }

    pub fn frame(&self) -> Option<Frame> {
        match self {
            Self::Planned { frame }
            | Self::Bound { frame, .. }
            | Self::Keyed { frame, .. }
            | Self::Receipted { frame, .. }
            | Self::Barriered { frame, .. } => Some(*frame),
            _ => None,
        }
    }

    pub fn source(&self) -> Option<&SourceHandle> {
        match self {
            Self::Bound { source, .. }
            | Self::Receipted { source, .. }
            | Self::Barriered { source, .. } => Some(source),
            Self::Keyed { source, .. }
            | Self::OutcomeCommitted { source, .. }
            | Self::CleanupDone { source, .. }
            | Self::Retired { source, .. } => source.as_ref(),
            _ => None,
        }
    }

    pub fn receipts(&self) -> Option<&Receipts> {
        match self {
            Self::Receipted { receipts, .. }
            | Self::Barriered { receipts, .. }
            | Self::OutcomeCommitted { receipts, .. }
            | Self::CleanupDone { receipts, .. }
            | Self::Retired { receipts, .. } => Some(receipts),
            _ => None,
        }
    }

    pub fn outcome(&self) -> Option<Outcome> {
        match self {
            Self::OutcomeCommitted { outcome, .. } | Self::CleanupDone { outcome, .. } => {
                Some(*outcome)
            }
            _ => None,
        }
    }

    pub fn unresolved(&self) -> bool {
        matches!(
            self,
            Self::Planned { .. }
                | Self::Bound { .. }
                | Self::Keyed { .. }
                | Self::Receipted { .. }
                | Self::Barriered { .. }
        )
    }

    pub fn may_have_sent(&self) -> bool {
        !matches!(
            self,
            Self::Planned { .. }
                | Self::Bound { .. }
                | Self::NotSent { .. }
                | Self::Abandoned { .. }
        )
    }

    pub(super) fn apply(&self, command: &Command) -> Result<Option<Self>, Refusal> {
        let illegal = || Refusal::Illegal {
            phase: self.name(),
            command: command.name(),
        };
        if let Some(outcome) = command.outcome() {
            if !outcome.valid() {
                return Err(Refusal::InvalidOutcome);
            }
            if let Some(fixed) = self.outcome() {
                return if fixed == outcome {
                    Ok(None)
                } else {
                    Err(Refusal::OutcomeFixed)
                };
            }
        }
        let committed = |source: Option<&SourceHandle>, receipts: Option<&Receipts>| {
            let outcome = command.outcome().ok_or_else(illegal)?;
            Ok(Some(Self::OutcomeCommitted {
                source: source.cloned(),
                receipts: receipts.cloned().unwrap_or_default(),
                outcome,
                withdrawal_notice_acked: false,
            }))
        };
        match (self, command) {
            (Self::Planned { frame }, Command::BindSource(source)) => Ok(Some(Self::Bound {
                source: source.clone(),
                frame: *frame,
            })),
            (Self::Planned { frame } | Self::Bound { frame, .. }, Command::MarkKeyed) => {
                Ok(Some(Self::Keyed {
                    source: self.source().cloned(),
                    frame: *frame,
                }))
            }
            (Self::Planned { frame } | Self::Bound { frame, .. }, Command::MarkNotSent) => {
                Ok(Some(Self::NotSent {
                    frame_hash: frame.hash,
                }))
            }
            (Self::Planned { frame } | Self::Bound { frame, .. }, Command::MarkAbandoned) => {
                Ok(Some(Self::Abandoned {
                    frame_hash: frame.hash,
                }))
            }
            (Self::NotSent { .. }, Command::MarkNotSent)
            | (Self::Abandoned { .. }, Command::MarkAbandoned)
            | (Self::Keyed { .. } | Self::Receipted { .. }, Command::MarkKeyed) => Ok(None),
            (
                Self::Keyed {
                    source: None,
                    frame,
                },
                Command::BindSource(source),
            ) => Ok(Some(Self::Keyed {
                source: Some(source.clone()),
                frame: *frame,
            })),
            (Self::Keyed { source: None, .. }, Command::RecordReceipt(_)) => Err(Refusal::Unbound),
            (
                Self::Keyed {
                    source: Some(source),
                    frame,
                },
                Command::RecordReceipt(receipt),
            ) => Ok(Some(Self::Receipted {
                source: source.clone(),
                frame: *frame,
                receipts: Receipts::from([(receipt.kind, receipt.clone())]),
            })),
            (
                Self::Receipted {
                    source,
                    frame,
                    receipts,
                },
                Command::RecordReceipt(receipt),
            ) => {
                match receipts.get(&receipt.kind) {
                    Some(held) if held == receipt => return Ok(None),
                    Some(_) => return Err(Refusal::ReceiptConflict),
                    None => {}
                }
                let mut receipts = receipts.clone();
                receipts.insert(receipt.kind, receipt.clone());
                Ok(Some(Self::Receipted {
                    source: source.clone(),
                    frame: *frame,
                    receipts,
                }))
            }
            (
                Self::Receipted {
                    source,
                    frame,
                    receipts,
                },
                Command::RecordBarrier(barrier),
            ) => Ok(Some(Self::Barriered {
                source: source.clone(),
                frame: *frame,
                receipts: receipts.clone(),
                barrier: barrier.clone(),
            })),
            (
                Self::Keyed { .. },
                Command::CommitOutcome(Outcome {
                    disposition: Disposition::Withdrawn | Disposition::Transferred,
                    ..
                }),
            )
            | (Self::Keyed { .. } | Self::Receipted { .. }, Command::CommitControl(_))
            | (Self::Barriered { .. }, Command::CommitControl(_))
            | (Self::Barriered { .. }, Command::CommitAbstain { source_idle: true }) => {
                committed(self.source(), self.receipts())
            }
            (
                Self::Receipted { .. },
                Command::CommitOutcome(Outcome {
                    disposition: Disposition::Cancelled,
                    range: Some(_),
                }),
            )
            | (
                Self::Receipted { .. },
                Command::CommitOutcome(Outcome {
                    disposition:
                        Disposition::Executed | Disposition::Withdrawn | Disposition::Transferred,
                    ..
                }),
            ) => committed(self.source(), self.receipts()),
            (
                Self::Barriered {
                    barrier:
                        Barrier {
                            superseded_by: Some(exact),
                        },
                    ..
                },
                Command::CommitSuperseded(evidence),
            ) if exact == evidence => committed(self.source(), self.receipts()),
            (
                Self::OutcomeCommitted {
                    source,
                    receipts,
                    outcome,
                    withdrawal_notice_acked,
                },
                Command::AckWithdrawalNotice,
            ) if outcome.disposition == Disposition::Withdrawn => {
                if *withdrawal_notice_acked {
                    return Ok(None);
                }
                Ok(Some(Self::OutcomeCommitted {
                    source: source.clone(),
                    receipts: receipts.clone(),
                    outcome: *outcome,
                    withdrawal_notice_acked: true,
                }))
            }
            (
                Self::OutcomeCommitted {
                    source,
                    receipts,
                    outcome,
                    ..
                },
                Command::AckCleanup,
            ) => Ok(Some(Self::CleanupDone {
                source: source.clone(),
                receipts: receipts.clone(),
                outcome: *outcome,
            })),
            (
                Self::CleanupDone {
                    source,
                    receipts,
                    outcome,
                },
                Command::Retire,
            ) => Ok(Some(Self::Retired {
                source: source.clone(),
                receipts: receipts.clone(),
                disposition: outcome.disposition,
            })),
            (Self::CleanupDone { .. }, Command::AckCleanup)
            | (Self::Retired { .. }, Command::Retire) => Ok(None),
            _ => Err(illegal()),
        }
    }
}
