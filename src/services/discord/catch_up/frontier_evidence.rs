use super::super::recovery_known_ids::RecoveryKnownIdArm;
use super::classification::CatchUpClassification;
use super::phase2::Phase2EnqueueCommit;
use super::settled_frontier::SettledFrontier;

impl SettledFrontier {
    pub(super) fn record_skipped(
        &mut self,
        message_id: u64,
        outcome: CatchUpClassification,
        arm: Option<RecoveryKnownIdArm>,
    ) {
        use CatchUpClassification::*;
        use RecoveryKnownIdArm::*;

        match outcome {
            Duplicate => match arm {
                Some(
                    ActiveTurn | Dispatched | V2Delivered | InjectedObserved | InjectedUnconfirmed,
                ) => self.settle(message_id),
                Some(Queued | AbsorbedActiveTurn) | None => self.seal(message_id),
            },
            SystemKind | SelfAuthored | TooOld | Settled | Empty | NotAllowed => {
                self.settle(message_id)
            }
            Recover => self.seal(message_id),
        }
    }

    pub(super) fn record_duplicate_commit(&mut self, message_id: u64, commit: Phase2EnqueueCommit) {
        use Phase2EnqueueCommit::*;

        match commit {
            Accepted => self.settle(message_id),
            DuplicateQueued | NotYetEvidenced | Capacity | Deferred => self.seal(message_id),
        }
    }
}
