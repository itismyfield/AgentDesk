#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryOutcome {
    Delivered,
    FreshDelivered {
        committed_to: Option<u64>,
        persistence_recorded: bool,
    },
    NotDelivered,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelaySinkOutcome {
    FrameAccepted,
    TerminalDelivered,
    TerminalFreshDelivered {
        committed_to: Option<u64>,
        persistence_recorded: bool,
    },
    TerminalNotDelivered,
    #[allow(dead_code)]
    TerminalUnknown,
}

impl RelaySinkOutcome {
    pub fn terminal_delivered(self) -> bool {
        matches!(self, Self::TerminalDelivered)
    }

    pub fn terminal_fresh_delivered(self) -> Option<(Option<u64>, bool)> {
        match self {
            Self::TerminalFreshDelivered {
                committed_to,
                persistence_recorded,
            } => Some((committed_to, persistence_recorded)),
            _ => None,
        }
    }

    pub fn terminal_not_delivered(self) -> bool {
        matches!(self, Self::TerminalNotDelivered)
    }

    pub fn terminal_unknown(self) -> bool {
        matches!(self, Self::TerminalUnknown)
    }
}
