use super::*;
use crate::domain::human_input::native_source::Episode;
use crate::services::tui_input::human_frame::history::v2::native;
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, PendingQueueItem,
    queued_head::{
        QueueIdentity,
        v2::WriterLease,
        v2_types::{AttemptRef, AttemptSource},
    },
};
use Refusal::ImportBlocked;
use sha2::{Digest, Sha256};

impl ChannelStore {
    #[cfg(unix)]
    pub async fn recover_revert_no_key(
        &mut self,
        persistence: &crate::services::turn_orchestrator::QueuePersistenceContext,
        mailbox: impl FnOnce() -> ChannelMailboxHandle,
    ) -> Result<(), StoreError> {
        if !self.is_activated() {
            return Err(StoreError::Refused(Refusal::ForeignSource));
        }
        let channel = self.settlement().channel();
        let mut debts = Vec::new();
        for (id, input) in self.settlement().attempts() {
            let Some((attr, live, debt)) = input.attribution.as_ref().and_then(|attr| {
                let live = attr.live.as_ref()?;
                Some((attr, live, live.queue_refusal.as_ref()?))
            }) else {
                continue;
            };
            let (expected_id, ticket) = attr.ids(&self.namespace);
            let reason = match (debt, &input.phase) {
                (NoKeyQueueDebt::Refused(reason), AttemptPhase::NotSent { .. }) => {
                    Some(reason.clone())
                }
                (NoKeyQueueDebt::Interrupted, AttemptPhase::Abandoned { .. }) => None,
                _ => return Err(StoreError::Refused(Refusal::EffectMismatch)),
            };
            if *id != expected_id
                || input.ticket != ticket
                || live.ticket.channel_id != channel
                || live.ticket.owning_episode != attr.owning_episode
            {
                return Err(StoreError::Refused(Refusal::ForeignSource));
            }
            debts.push((
                id.clone(),
                attr.key.clone(),
                attr.members().cloned().collect::<Vec<_>>(),
                live.ticket.clone(),
                reason,
            ));
        }
        if debts.is_empty() {
            return Ok(());
        }
        let mailbox = mailbox();
        mailbox
            .v2_ensure_revert_channel(
                persistence,
                poise::serenity_prelude::ChannelId::new(channel),
            )
            .await
            .map_err(StoreError::Unconfirmed)?;
        for (id, key, members, ticket, reason) in debts {
            mailbox
                .v2_request(move |slot| {
                    slot.as_mut()
                        .ok_or("activated native queue missing")?
                        .replay_committed_no_key(&key, &members, &ticket, reason)
                })
                .await
                .map_err(StoreError::Unconfirmed)?;
            self.commit_new(
                self.settlement().epoch(),
                SettlementEvent::RevertNoKeyAcknowledged(id),
            )
            .await?;
        }
        Ok(())
    }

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
        let expected = mailbox
            .v2_native_reservation(key, original, &namespace)
            .await
            .map_err(StoreError::Reservation)?;
        let attribution = Attribution {
            key: key.clone(),
            followers: expected.followers.clone(),
            owning_episode: expected.episode.clone(),
            history_digest: None,
            live: None,
        };
        for input in attribution.originals() {
            state
                .committed
                .check_floor(input)
                .map_err(StoreError::Refused)?;
            if state
                .committed
                .inputs
                .get(&input)
                .is_some_and(|held| held.may_have_sent || held.delivered.is_some())
            {
                return Err(StoreError::Refused(Refusal::KeyAlreadyIssued));
            }
        }
        let (attempt, ticket) = attribution.ids(&namespace);
        let plan = SettlementEvent::Plan {
            attempt: attempt.clone(),
            ticket,
            frame: attribution.frame(Sha256::digest(expected.frame.as_bytes()).into()),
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
                Ok((expected.frame, permit.consume(&active)?))
            })
            .await
            .map_err(StoreError::Reservation)?;
        Ok(issue(key, &text, &mut lease))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attribution {
    pub key: AttemptRef,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub followers: Vec<QueueIdentity>,
    pub owning_episode: Option<Episode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    history_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) live: Option<Box<LiveRegistration>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct LiveRegistration {
    pub(super) ticket: native::Ticket,
    exact_frame_hash: String,
    frame_class_hash: String,
    pub(super) receipts: Vec<(String, Receipt)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) queue_refusal: Option<NoKeyQueueDebt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) source_grant: Option<super::SourceGrant>,
    #[serde(default)]
    pub(super) planned_epoch: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum NoKeyQueueDebt {
    Refused(String),
    Interrupted,
}

impl Attribution {
    fn members(&self) -> impl Iterator<Item = &QueueIdentity> {
        std::iter::once(&self.key.identity).chain(&self.followers)
    }

    pub(super) fn originals(&self) -> impl Iterator<Item = u64> + '_ {
        self.members()
            .flat_map(|m| &m.sources)
            .map(|s| s.message_id)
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

    fn frame(&self, digest: [u8; 32]) -> Frame {
        let offset = match &self.key.attempt.source {
            AttemptSource::Existing { offset, .. } => *offset,
            AttemptSource::PreSource { .. } => 0,
        };
        Frame {
            hash: FrameHash::Sha256(digest),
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
            || self.members().any(|member| {
                !member.sources.iter().any(|s| {
                    s.message_id == member.primary
                        && s.queued_generation == member.queued_generation
                }) || member
                    .sources
                    .iter()
                    .any(|s| s.message_id == 0 || !inputs.insert(s.message_id))
            })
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
    use crate::services::turn_orchestrator::queued_head::{HeadPhase, v2_types::SnapshotV2};
    use native::Disposition as Legacy;
    use native::proof::Evidence;

    #[derive(Clone, Debug, PartialEq, Eq, Serialize)]
    pub struct Membership {
        pub uuid: String,
        pub receipt: Receipt,
    }

    #[derive(Clone, Debug, PartialEq, Eq, Serialize)]
    pub struct HistoryRecord {
        namespace: String,
        registration: native::Ticket,
        frame_hash: String,
        rows: Vec<String>,
        followers: Vec<QueueIdentity>,
        pub saved: native::Settlement,
        queue: Option<(AttemptRef, HeadPhase)>,
        pub pre_key_discard: Option<AttemptRef>,
        pub source: Option<SourceHandle>,
        pub membership: Vec<Membership>,
        pub superseded_by: Option<(AttemptId, Receipt)>,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct HistoryBatch {
        records: Vec<HistoryRecord>,
    }

    struct Normalized<'a> {
        record: &'a HistoryRecord,
        attribution: Box<Attribution>,
        ticket: Ticket,
        frame: Frame,
        send: Command,
        barrier: Option<Barrier>,
        terminal: Option<Command>,
    }

    impl Normalized<'_> {
        fn resumes(&self, old: &Attempt) -> Result<bool, Refusal> {
            let phase = &old.phase;
            let exact = old.attribution.as_ref() == Some(&self.attribution);
            let receipts = phase.receipts();
            let incomplete = receipts.is_some_and(|rows| {
                (old.attribution.is_none() && !rows.is_empty()) || rows.values().any(|r| r.end == 0)
            }) || matches!(phase.barrier(), Some(Barrier::Superseded(Supersession::NativeReceipt { receipt, .. })) if receipt.end == 0);
            if !incomplete || !phase.unresolved() {
                return exact.then_some(false).ok_or(ImportBlocked);
            }
            let frame = phase.frame().ok_or(ImportBlocked)?;
            if old.ticket != self.ticket
                || !old.originals().eq(self.attribution.originals())
                || old.attribution.as_ref().is_some_and(|a| {
                    !exact
                        && (a.history_digest.is_some()
                            || a.key != self.attribution.key
                            || a.followers != self.attribution.followers
                            || a.owning_episode != self.attribution.owning_episode)
                })
                || frame.offset != self.frame.offset
                || !frame.hash.could_match(self.frame.hash)
                || phase.source() != self.record.source.as_ref()
                || receipts.is_none_or(|rows| rows.len() != self.record.membership.len())
                || phase.barrier().is_some() && self.barrier.is_none()
            {
                return Err(ImportBlocked);
            }
            Ok(true)
        }
    }

    impl HistoryRecord {
        pub fn new(reg: &native::EvidenceRegistration, saved: native::Settlement) -> Self {
            Self {
                namespace: reg.namespace.clone(),
                registration: reg.ticket.clone(),
                frame_hash: reg.exact_frame_hash.clone(),
                rows: reg.receipts.clone(),
                followers: Vec::new(),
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
            let (key, _) = self.queue.as_ref().ok_or(ImportBlocked)?;
            if channel == 0
                || reg.channel_id != channel
                || reg != &self.saved.ticket
                || key.attempt.target.execution_nonce.is_empty()
                || self
                    .pre_key_discard
                    .as_ref()
                    .is_some_and(|other| other != key)
            {
                return Err(ImportBlocked);
            }
            let bytes = serde_json::to_vec(self).map_err(|_| ImportBlocked)?;
            let attribution = Box::new(Attribution {
                key: key.clone(),
                followers: self.followers.clone(),
                owning_episode: reg.owning_episode.clone(),
                history_digest: Some(blake3::hash(&bytes).to_hex().to_string()),
                live: None,
            });
            let (id, ticket) = attribution.ids(&self.namespace);
            attribution.validate(&id, ticket)?;
            let mut digest = [0; 32];
            hex::decode_to_slice(&self.frame_hash, &mut digest).map_err(|_| ImportBlocked)?;
            let frame = attribution.frame(digest);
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
            let mut kinds = BTreeSet::new();
            for member in &self.membership {
                let (begin, end) = (member.receipt.row, member.receipt.end);
                if member.uuid.is_empty()
                    || !rows.insert(&member.uuid)
                    || !kinds.insert(member.receipt.kind)
                    || !self.rows.contains(&member.uuid)
                    || member.receipt.source != handle.source
                    || member.receipt.generation != handle.generation
                    || begin < frame.offset.max(s.offset)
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
                .any(|m| m.uuid == uuid && [m.receipt.row, m.receipt.end] == range)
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
                    Legacy::Cancelled => Control::Cancelled { row: intent.row },
                    Legacy::OperatorReleased => Control::OperatorReleased {
                        row: intent.row,
                        hold_bound_notice: intent.hold_bound_notice,
                    },
                    _ => return Err(ImportBlocked),
                }));
            }
            if let Some(value) = native {
                let proof: Evidence =
                    serde_json::from_value(value.clone()).map_err(|_| ImportBlocked)?;
                self.validate_proof(outcome, &proof)?;
                if let Some(Barrier::Superseded(Supersession::NativeReceipt { receipt, .. })) =
                    barrier
                    && proof.closer_range != Some((receipt.row, receipt.end))
                {
                    return Err(ImportBlocked);
                }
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
            mut records: Vec<HistoryRecord>,
            snapshot: &SnapshotV2,
        ) -> Result<Option<u64>, StoreError> {
            for record in &mut records {
                if record.namespace != self.namespace {
                    return Err(StoreError::Refused(ImportBlocked));
                }
                let key = serde_json::from_value(record.registration.key.clone())
                    .map_err(|_| StoreError::Refused(ImportBlocked))?;
                let (phase, followers) = snapshot
                    .native_members(
                        &key,
                        self.settlement().channel,
                        &self.namespace,
                        &record.frame_hash,
                    )
                    .ok_or(StoreError::Refused(ImportBlocked))?;
                record.queue = Some((key, phase));
                record.followers = followers;
            }
            self.apply(epoch, SettlementEvent::Restore(HistoryBatch { records }))
        }
    }

    impl ChannelSettlement {
        pub(in super::super) fn restore(
            &self,
            next: &mut State,
            batch: HistoryBatch,
        ) -> Result<bool, Refusal> {
            let mut unique = BTreeMap::new();
            for record in &batch.records {
                let (id, normalized) = record.normalize(self.channel)?;
                if let Some(old) = next.attempts.get(&id)
                    && !normalized.resumes(old)?
                {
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
                    .map_err(|_| ImportBlocked)
            };
            for (id, item) in &unique {
                if let Some(old) = next.attempts.get_mut(id) {
                    old.attribution = Some(item.attribution.clone());
                    continue;
                }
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
                    if self.attempt(id).is_some()
                        && next.rows.get(&row_key(&member.receipt)) != Some(id)
                    {
                        return Err(ImportBlocked);
                    }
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
