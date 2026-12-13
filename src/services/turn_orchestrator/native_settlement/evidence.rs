use super::*;
use crate::domain::human_input::native_source::Episode;
use crate::services::tui_input::human_frame::history::v2::native;
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, PendingQueueItem,
    queued_head::{
        v2::WriterLease,
        v2_types::{AttemptRef, AttemptSource},
    },
};
use Refusal::ImportBlocked;

impl ChannelStore {
    pub async fn with_first_key<R>(
        &mut self,
        epoch: u64,
        mailbox: &ChannelMailboxHandle,
        key: &AttemptRef,
        original: &PendingQueueItem,
        issue: impl FnOnce(&AttemptRef, &str, &mut WriterLease) -> R,
    ) -> Result<R, StoreError> {
        let state = self.settlement();
        if epoch != state.epoch() {
            return Err(StoreError::Refused(Refusal::StaleEpoch));
        }
        if original.channel_id != Some(state.channel) {
            return Err(StoreError::Refused(Refusal::ForeignSource));
        }
        let namespace = self.namespace.clone();
        let (active, item, scope) = (key.clone(), original.clone(), namespace.clone());
        for source in &key.identity.sources {
            let input = source.message_id;
            state
                .committed
                .check_floor(input)
                .map_err(StoreError::Refused)?;
            let held = state.committed.observed(input);
            if held.may_have_sent || held.delivered.is_some() {
                return Err(StoreError::Refused(Refusal::KeyAlreadyIssued));
            }
        }
        let (expected, episode) = mailbox
            .v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("V2 not adopted")?;
                let reservation = owner.native_reservation(&active, &item, &scope)?;
                let intent = owner
                    .snapshot
                    .head_injection
                    .as_ref()
                    .and_then(|h| h.payload.as_ref())
                    .and_then(|p| p.attribution.get("native_intent"));
                let episode = intent.map(|_| owner.native_intent()).transpose()?.flatten();
                Ok((reservation, episode))
            })
            .await
            .map_err(StoreError::Reservation)?;
        let attribution = Attribution {
            key: key.clone(),
            owning_episode: episode,
            history_digest: None,
        };
        let (attempt, ticket) = attribution.ids(&namespace);
        let plan = SettlementEvent::Plan {
            attempt: attempt.clone(),
            ticket,
            frame: attribution.frame(&expected.1),
            attribution: Some(Box::new(attribution)),
        };
        self.commit_new(epoch, plan).await?;
        let valid = mailbox
            .v2_native_reservation(key, original, &namespace)
            .await
            .is_ok_and(|current| current == expected);
        let command = if valid {
            Command::MarkKeyed
        } else {
            Command::MarkAbandoned
        };
        self.commit_new(epoch, SettlementEvent::Attempt { attempt, command })
            .await?;
        if !valid {
            return Err(StoreError::Reservation(
                "native reservation replaced".into(),
            ));
        }
        let (active, item) = (key.clone(), original.clone());
        let (text, mut lease) = mailbox
            .v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("V2 not adopted")?;
                if owner.native_reservation(&active, &item, &namespace)? != expected {
                    return Err("native reservation replaced".into());
                }
                let clock = || chrono::Utc::now().timestamp_millis().max(0) as u64;
                let permit = owner.arm_bootstrap(&active, clock())?;
                owner.approve_first_key(&active, &clock)?;
                Ok((expected.1, permit.consume(&active)?))
            })
            .await
            .map_err(StoreError::Reservation)?;
        Ok(issue(key, &text, &mut lease))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attribution {
    pub key: AttemptRef,
    pub owning_episode: Option<Episode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    history_digest: Option<String>,
}

impl Attribution {
    pub(super) fn originals(&self) -> impl Iterator<Item = u64> + '_ {
        self.key.identity.sources.iter().map(|s| s.message_id)
    }

    fn ids(&self, namespace: &str) -> (AttemptId, Ticket) {
        let q = &self.key.identity;
        (
            AttemptId {
                namespace: namespace.into(),
                key: self.key.attempt.nonce.clone(),
            },
            Ticket {
                input: q.primary,
                generation: q.queued_generation,
            },
        )
    }

    fn frame(&self, text: &str) -> Frame {
        let offset = match &self.key.attempt.source {
            AttemptSource::Existing { offset, .. } => *offset,
            AttemptSource::PreSource { .. } => 0,
        };
        let mut bytes = [0; 8];
        bytes.copy_from_slice(&blake3::hash(text.as_bytes()).as_bytes()[..8]);
        Frame {
            hash: u64::from_le_bytes(bytes),
            offset,
        }
    }

    pub(super) fn validate(&self, id: &AttemptId, ticket: Ticket) -> Result<(), Refusal> {
        let attempt = &self.key.attempt;
        let mut inputs = BTreeSet::new();
        if id.key.trim().is_empty()
            || id.namespace.trim().is_empty()
            || id.namespace.split('/').next() != Some(attempt.provider.as_str())
            || self.ids(&id.namespace) != (id.clone(), ticket)
            || self.key.identity.sources.iter().any(|s| {
                s.message_id == 0
                    || !inputs.insert(s.message_id)
                    || (s.message_id == ticket.input && s.queued_generation != ticket.generation)
            })
            || !inputs.contains(&ticket.input)
        {
            return Err(ImportBlocked);
        }
        if let Some(episode) = &self.owning_episode {
            native::Intent::Primary(episode.clone())
                .episode(ticket.input)
                .map_err(|_| ImportBlocked)?;
        }
        Ok(())
    }
}

#[cfg(unix)]
pub use history::{HistoryBatch, HistoryRecord, Membership};

#[cfg(unix)]
mod history {
    use super::*;
    use crate::services::tui_o::writer::input_facts::native::Evidence;
    use crate::services::turn_orchestrator::queued_head::HeadPhase;
    use native::Disposition as Legacy;
    use sha2::{Digest, Sha256};

    #[derive(Clone, Debug, PartialEq, Eq, Serialize)]
    pub struct Membership {
        pub uuid: String,
        pub range: [u64; 2],
        pub receipt: Receipt,
    }

    #[derive(Clone, Debug, PartialEq, Eq, Serialize)]
    pub struct HistoryRecord {
        namespace: String,
        registration: native::Ticket,
        frame_hash: String,
        rows: Vec<String>,
        pub text: String,
        pub saved: native::Settlement,
        pub queue: Option<(AttemptRef, HeadPhase)>,
        pub pre_key_discard: Option<AttemptRef>,
        pub source: Option<SourceHandle>,
        pub membership: Vec<Membership>,
        pub superseded_by: Option<(AttemptId, Receipt)>,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct HistoryBatch(Vec<HistoryRecord>);

    struct Normalized<'a> {
        record: &'a HistoryRecord,
        attribution: Box<Attribution>,
        ticket: Ticket,
        frame: Frame,
        send: Command,
        barrier: Option<Barrier>,
        terminal: Option<Command>,
    }

    impl HistoryRecord {
        pub fn new(
            reg: &native::EvidenceRegistration,
            saved: native::Settlement,
            text: String,
        ) -> Self {
            Self {
                namespace: reg.namespace.clone(),
                registration: reg.ticket.clone(),
                frame_hash: reg.exact_frame_hash.clone(),
                rows: reg.receipts.clone(),
                text,
                saved,
                queue: None,
                pre_key_discard: None,
                source: None,
                membership: Vec::new(),
                superseded_by: None,
            }
        }

        fn normalize(&self, channel: u64) -> Result<(AttemptId, Normalized<'_>), Refusal> {
            let reg = &self.registration;
            let key: AttemptRef =
                serde_json::from_value(reg.key.clone()).map_err(|_| ImportBlocked)?;
            if channel == 0
                || reg.channel_id != channel
                || reg != &self.saved.ticket
                || self.text.is_empty()
                || self.frame_hash != hex::encode(Sha256::digest(self.text.as_bytes()))
                || key.attempt.target.execution_nonce.is_empty()
                || self.queue.as_ref().is_some_and(|(other, _)| other != &key)
                || self
                    .pre_key_discard
                    .as_ref()
                    .is_some_and(|other| other != &key)
            {
                return Err(ImportBlocked);
            }
            let bytes = serde_json::to_vec(self).map_err(|_| ImportBlocked)?;
            let attribution = Box::new(Attribution {
                key,
                owning_episode: reg.owning_episode.clone(),
                history_digest: Some(blake3::hash(&bytes).to_hex().to_string()),
            });
            let (id, ticket) = attribution.ids(&self.namespace);
            attribution.validate(&id, ticket)?;
            let frame = attribution.frame(&self.text);
            self.validate_source(&attribution.key, frame)?;
            let send = self.send()?;
            let mut barrier =
                Barrier::from_stored(&self.namespace, &self.saved).map_err(|_| ImportBlocked)?;
            if let Some((by, receipt)) = &self.superseded_by {
                if barrier.is_some() || by.namespace != id.namespace {
                    return Err(ImportBlocked);
                }
                barrier = Some(Barrier::Superseded(Supersession::NativeReceipt {
                    by: by.clone(),
                    receipt: receipt.clone(),
                }));
            }
            if let Some(raw) = self.saved.extra.get("foreign_prompt_barrier") {
                let uuid = raw["membership_row"].as_str().ok_or(ImportBlocked)?;
                let range = serde_json::from_value(raw["membership_range"].clone())
                    .map_err(|_| ImportBlocked)?;
                self.member(uuid, range)?;
            }
            let terminal = self
                .saved
                .outcome
                .as_ref()
                .map(|o| self.terminal(o, barrier.as_ref()))
                .transpose()?;
            Ok((
                id,
                Normalized {
                    record: self,
                    attribution,
                    ticket,
                    frame,
                    send,
                    barrier,
                    terminal,
                },
            ))
        }

        fn validate_source(&self, key: &AttemptRef, frame: Frame) -> Result<(), Refusal> {
            let reg = &self.registration;
            let (Some(s), Some(handle)) = (&reg.source, &self.source) else {
                return if reg.source.is_none()
                    && self.source.is_none()
                    && matches!(key.attempt.source, AttemptSource::PreSource { .. })
                    && self.membership.is_empty()
                    && self.rows.is_empty()
                {
                    Ok(())
                } else {
                    Err(ImportBlocked)
                };
            };
            s.validate_stored_identity(&reg.key)
                .map_err(|_| ImportBlocked)?;
            if handle.owner != reg.channel_id
                || handle.source.ino != s.file[1]
                || s.transcript.to_str() != Some(handle.source.path.as_str())
                || handle.range[0] != s.offset
                || handle.range[1] <= s.offset
                || self.rows.len() != self.membership.len()
            {
                return Err(ImportBlocked);
            }
            let mut rows = BTreeSet::new();
            for member in &self.membership {
                let [begin, end] = member.range;
                if member.uuid.is_empty()
                    || !rows.insert(&member.uuid)
                    || !self.rows.contains(&member.uuid)
                    || begin != member.receipt.row
                    || begin < frame.offset
                    || begin >= end
                    || end > handle.range[1]
                {
                    return Err(ImportBlocked);
                }
            }
            Ok(())
        }

        fn member(&self, uuid: &str, range: [u64; 2]) -> Result<(), Refusal> {
            self.membership
                .iter()
                .any(|m| m.uuid == uuid && m.range == range)
                .then_some(())
                .ok_or(ImportBlocked)
        }

        fn send(&self) -> Result<Command, Refusal> {
            let saved = &self.saved;
            let flag = |name: &str| match saved.extra.get(name) {
                None => Ok(false),
                Some(v) => v.as_bool().ok_or(ImportBlocked),
            };
            let keyed = flag("any_key")?;
            let not_sent = flag("not_sent")?;
            let discarded = self.pre_key_discard.is_some();
            let uncertain = matches!(
                self.queue,
                Some((_, HeadPhase::MayHaveSent | HeadPhase::Unknown))
            );
            if (not_sent || discarded) && (uncertain || keyed)
                || (!keyed || self.source.is_none())
                    && (!self.membership.is_empty()
                        || saved.outcome.is_some()
                        || self.superseded_by.is_some()
                        || saved.extra.contains_key("foreign_prompt_barrier"))
                || (saved.withdrawal_notice || saved.cleanup_complete) && saved.outcome.is_none()
            {
                return Err(ImportBlocked);
            }
            Ok(if not_sent {
                Command::MarkNotSent
            } else if discarded {
                Command::MarkAbandoned
            } else {
                Command::MarkKeyed
            })
        }

        fn terminal(
            &self,
            outcome: &native::Outcome,
            barrier: Option<&Barrier>,
        ) -> Result<Command, Refusal> {
            let range = outcome.range;
            let control = outcome.extra.get("control_proof");
            let native = outcome.extra.get("native_proof");
            let withdrawn = outcome.disposition == Legacy::WithdrawnNotExecuted;
            if self.saved.withdrawal_notice && !withdrawn
                || withdrawn && self.saved.cleanup_complete && !self.saved.withdrawal_notice
            {
                return Err(ImportBlocked);
            }
            if let Some(value) = control {
                let intent: native::control::Intent =
                    serde_json::from_value(value.clone()).map_err(|_| ImportBlocked)?;
                if native.is_some()
                    || barrier.is_some()
                    || !intent.validates(&self.namespace, &self.registration, outcome)
                {
                    return Err(ImportBlocked);
                }
                return Ok(Command::CommitControl(match outcome.disposition {
                    Legacy::Cancelled => Control::Cancelled,
                    Legacy::OperatorReleased => Control::OperatorReleased,
                    _ => return Err(ImportBlocked),
                }));
            }
            if let Some(value) = native {
                let proof: Evidence =
                    serde_json::from_value(value.clone()).map_err(|_| ImportBlocked)?;
                self.validate_proof(outcome, &proof)?;
            } else if !matches!(
                barrier,
                Some(Barrier::Superseded(Supersession::NativeReceipt { .. }))
            ) {
                return Err(ImportBlocked);
            }
            if let Some(Barrier::Superseded(proof)) = barrier {
                if outcome.disposition != Legacy::Cancelled {
                    return Err(ImportBlocked);
                }
                if let Some([start, end]) = range
                    && (!self.membership.iter().any(|m| m.range[1] == start)
                        || end > self.source.as_ref().ok_or(ImportBlocked)?.range[1])
                {
                    return Err(ImportBlocked);
                }
                return Ok(Command::CommitSuperseded {
                    proof: proof.clone(),
                    range,
                });
            }
            let disposition = match outcome.disposition {
                Legacy::Executed => Disposition::Executed,
                Legacy::Cancelled => Disposition::Cancelled,
                Legacy::WithdrawnNotExecuted => Disposition::Withdrawn,
                Legacy::TransferredUnverified => Disposition::Transferred,
                Legacy::OperatorReleased => return Err(ImportBlocked),
            };
            Ok(Command::CommitOutcome(Outcome { disposition, range }))
        }

        fn validate_proof(
            &self,
            outcome: &native::Outcome,
            proof: &Evidence,
        ) -> Result<(), Refusal> {
            let source = self.source.as_ref().ok_or(ImportBlocked)?;
            let (start, end) = proof.range;
            if proof.namespace != self.namespace
                || proof.ticket != self.registration
                || proof.disposition != outcome.disposition
                || outcome.range != Some([start, end])
                || start < source.range[0]
                || start >= end
                || end > source.range[1]
                || proof.raw.as_ref().is_some_and(|w| !w.seals(proof))
            {
                return Err(ImportBlocked);
            }
            match (
                &proof.disposition,
                &proof.run,
                proof.membership_range,
                proof.closer_range,
                &proof.membership_row,
            ) {
                (
                    Legacy::Cancelled | Legacy::Executed,
                    Some(_),
                    Some((a, b)),
                    Some((c, d)),
                    Some(row),
                ) if b == start && b <= c && c < d && d == end => self.member(row, [a, b]),
                (
                    Legacy::TransferredUnverified | Legacy::WithdrawnNotExecuted,
                    None,
                    None,
                    None,
                    None,
                ) => Ok(()),
                _ => Err(ImportBlocked),
            }
        }
    }

    impl ChannelStore {
        pub fn restore_history(
            &mut self,
            epoch: u64,
            records: Vec<HistoryRecord>,
        ) -> Result<Option<u64>, StoreError> {
            if records.iter().any(|r| r.namespace != self.namespace) {
                return Err(StoreError::Refused(ImportBlocked));
            }
            self.apply(epoch, SettlementEvent::Restore(HistoryBatch(records)))
        }
    }

    impl ChannelSettlement {
        pub(in super::super) fn restore(
            &self,
            next: &mut State,
            batch: HistoryBatch,
        ) -> Result<bool, Refusal> {
            let mut unique = BTreeMap::new();
            for record in &batch.0 {
                let (id, normalized) = record.normalize(self.channel)?;
                if let Some(old) = next.attempts.get(&id) {
                    if old.attribution.as_ref() != Some(&normalized.attribution) {
                        return Err(ImportBlocked);
                    }
                    continue;
                }
                if let Some(previous) = unique.insert(id, normalized)
                    && previous.record != record
                {
                    return Err(ImportBlocked);
                }
            }
            let replay = |state: &mut State, id: &AttemptId, command: &Command| {
                self.transition(state, id, command, Origin::VerifiedHistory)
                    .map_err(|_| ImportBlocked)?
                    .then_some(())
                    .ok_or(ImportBlocked)
            };
            for (id, item) in &unique {
                Self::plan(
                    next,
                    id.clone(),
                    item.ticket,
                    item.frame,
                    Some(item.attribution.clone()),
                )
                .map_err(|_| ImportBlocked)?;
                if let Some(source) = &item.record.source {
                    if next
                        .floor
                        .sources
                        .get(&source.source)
                        .is_some_and(|n| *n != source.ordinal)
                    {
                        return Err(ImportBlocked);
                    }
                    replay(next, id, &Command::BindSource(source.clone()))?;
                }
                replay(next, id, &item.send)?;
            }
            for (id, item) in &unique {
                for member in &item.record.membership {
                    replay(next, id, &Command::RecordReceipt(member.receipt.clone()))?;
                }
            }
            for (id, item) in &unique {
                let saved = &item.record.saved;
                if let Some(barrier) = &item.barrier {
                    replay(next, id, &Command::RecordBarrier(barrier.clone()))?;
                }
                if let Some(command) = &item.terminal {
                    replay(next, id, command)?;
                }
                if saved.withdrawal_notice {
                    replay(next, id, &Command::AckWithdrawalNotice)?;
                }
                if saved.cleanup_complete {
                    replay(next, id, &Command::AckCleanup)?;
                }
            }
            Ok(!unique.is_empty())
        }
    }
}
