use super::*;
use crate::domain::human_input::native_source::Episode;
use crate::services::turn_orchestrator::queued_head::{
    HeadPhase, QueueIdentity,
    v2_types::{AttemptRef, AttemptSource},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attribution {
    pub identity: QueueIdentity,
    pub owning_episode: Option<Episode>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LegacyEvidence {
    pub namespace: String,
    pub channel: u64,
    pub registration: AttemptRef,
    pub owning_episode: Option<Episode>,
    pub frame: Frame,
    pub queue: Option<(AttemptRef, HeadPhase)>,
    pub pre_key_discard: Option<AttemptRef>,
    pub any_key: bool,
    pub not_sent: bool,
    pub source: Option<SourceHandle>,
    pub verified_receipts: Vec<Receipt>,
    pub barrier: Option<Barrier>,
    pub outcome: Option<Outcome>,
    pub withdrawal_notice: bool,
    pub cleanup_complete: bool,
}

impl LegacyEvidence {
    fn send_command(&self, channel: u64) -> Result<Command, Refusal> {
        let key = &self.registration;
        let identity = &key.identity;
        if self.channel != channel
            || self.namespace.trim().is_empty()
            || self.namespace.split('/').next() != Some(key.attempt.provider.as_str())
            || key.attempt.nonce.trim().is_empty()
            || identity.primary == 0
            || !identity
                .sources
                .iter()
                .any(|s| s.message_id == identity.primary)
            || identity.sources.iter().any(|s| {
                s.message_id == 0
                    || (s.message_id == identity.primary
                        && s.queued_generation != identity.queued_generation)
            })
            || self.owning_episode.as_ref().is_some_and(|episode| {
                episode.user_message_id != identity.primary || episode.turn_nonce.is_empty()
            })
            || self.queue.as_ref().is_some_and(|(held, _)| held != key)
            || self
                .pre_key_discard
                .as_ref()
                .is_some_and(|held| held != key)
        {
            return Err(Refusal::ImportBlocked);
        }
        let source = self.source.as_ref().map(|handle| &handle.source);
        let mismatch = match &key.attempt.source {
            AttemptSource::Existing {
                transcript,
                file,
                offset,
                ..
            } => {
                self.frame.offset != *offset
                    || source.is_some_and(|s| s.path != *transcript || s.ino != file[1])
            }
            AttemptSource::PreSource {
                expected_transcript,
                ..
            } => source
                .zip(expected_transcript.as_ref())
                .is_some_and(|(s, path)| s.path != *path),
        };
        if mismatch {
            return Err(Refusal::ImportBlocked);
        }
        let settled = !self.verified_receipts.is_empty()
            || self.barrier.is_some()
            || self.outcome.is_some()
            || self.withdrawal_notice
            || self.cleanup_complete;
        if settled && (!self.any_key || self.source.is_none()) {
            return Err(Refusal::ImportBlocked);
        }
        let uncertain = matches!(
            self.queue,
            Some((_, HeadPhase::Unknown | HeadPhase::MayHaveSent))
        );
        if (self.not_sent || self.pre_key_discard.is_some()) && (uncertain || self.any_key) {
            return Err(Refusal::ImportBlocked);
        }
        Ok(if self.not_sent {
            Command::MarkNotSent
        } else if self.pre_key_discard.is_some() {
            Command::MarkAbandoned
        } else {
            Command::MarkKeyed
        })
    }

    fn restore_settlement(
        &self,
        mut apply: impl FnMut(Command) -> Result<bool, Refusal>,
    ) -> Result<(), Refusal> {
        if let Some(barrier) = &self.barrier {
            apply(Command::RecordBarrier(barrier.clone()))?;
        }
        if let Some(outcome) = self.outcome {
            let command = match outcome.disposition {
                Disposition::Cancelled if outcome.range.is_none() => {
                    match self.barrier.as_ref().and_then(|b| b.superseded_by.clone()) {
                        Some(proof) => Command::CommitSuperseded(proof),
                        None => Command::CommitControl(Control::Cancelled),
                    }
                }
                Disposition::Abstained if outcome.range.is_none() => {
                    Command::CommitAbstain { source_idle: true }
                }
                Disposition::OperatorReleased if outcome.range.is_none() => {
                    Command::CommitControl(Control::OperatorReleased)
                }
                _ => Command::CommitOutcome(outcome),
            };
            apply(command)?;
            if outcome.disposition == Disposition::Withdrawn
                && self.cleanup_complete
                && !self.withdrawal_notice
            {
                return Err(Refusal::ImportBlocked);
            }
        }
        if self.withdrawal_notice {
            apply(Command::AckWithdrawalNotice)?;
        }
        if self.cleanup_complete {
            apply(Command::AckCleanup)?;
        }
        Ok(())
    }
}

impl ChannelSettlement {
    pub(super) fn import_evidence(
        &self,
        next: &mut State,
        records: Vec<LegacyEvidence>,
    ) -> Result<bool, Refusal> {
        let replay = |state: &mut State, id: &AttemptId, command| {
            self.transition(state, id.clone(), &command, ReceiptOrigin::VerifiedHistory)
        };
        let mut staged = BTreeMap::new();
        for record in records {
            let command = record.send_command(self.channel)?;
            let (id, ticket) = evidence::registration(&record.namespace, &record.registration);
            if let Some(prior) = staged.get(&id) {
                if prior != &record {
                    return Err(Refusal::ImportBlocked);
                }
                continue;
            }
            let attribution = Box::new(Attribution {
                identity: record.registration.identity.clone(),
                owning_episode: record.owning_episode.clone(),
            });
            if !Self::plan(next, id.clone(), ticket, record.frame, Some(attribution))? {
                return Err(Refusal::ImportBlocked);
            }
            if let Some(source) = &record.source {
                if source.range[0] >= source.range[1] {
                    return Err(Refusal::ImportBlocked);
                }
                replay(next, &id, Command::BindSource(source.clone()))?;
            }
            replay(next, &id, command)?;
            staged.insert(id, record);
        }
        for (id, record) in &staged {
            for receipt in &record.verified_receipts {
                if receipt.row < record.frame.offset
                    || !replay(next, id, Command::RecordReceipt(receipt.clone()))?
                {
                    return Err(Refusal::ImportBlocked);
                }
            }
        }
        for (id, record) in &staged {
            record.restore_settlement(|command| replay(next, id, command))?;
        }
        Ok(!staged.is_empty())
    }
}
