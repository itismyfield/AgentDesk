use super::*;
#[cfg(any(test, feature = "test-support"))]
use std::sync::{Arc, Mutex};

#[derive(Debug, PartialEq, Eq)]
pub enum AdmitError {
    NotCommitted(String),
    Unpublished(String),
    DiscardedByClear,
    ClaimedSinceObservation,
    Full,
    Pending,
    Conflict(String),
    SourceAlreadyKnown,
}

impl AdmitError {
    pub fn is_pending(&self) -> bool {
        *self == Self::Pending
    }
}

impl From<AdmitError> for String {
    fn from(error: AdmitError) -> Self {
        format!("{error:?}")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admitted {
    Queued,
    Duplicate,
    RetainedOpaque,
}

enum State {
    New,
    Pending(String, Admitted),
    Done,
}

pub struct Custody {
    pub original: PendingQueueItem,
    state: State,
    ticket: Option<Ticket>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ticket(String);

impl Ticket {
    pub(crate) fn new(raw: &str) -> Result<Self, String> {
        let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        if raw.is_empty() || raw.len() > 64 || !raw.chars().all(plain) {
            return Err(format!("invalid admission ticket {raw:?}"));
        }
        Ok(Self(raw.to_string()))
    }

    pub(super) fn prefix(&self) -> String {
        format!("tk:{}:", self.0)
    }

    pub(super) fn receipt(&self, original: &PendingQueueItem) -> String {
        self.receipt_for(&original_digest(original))
    }

    fn receipt_for(&self, digest: &str) -> String {
        format!("{}{digest}", self.prefix())
    }
}

pub(super) fn canonical(original: &PendingQueueItem) -> serde_json::Value {
    let mut value = serde_json::to_value(original).expect("queue item serializes");
    if let Some(map) = value.as_object_mut() {
        for field in [
            "created_at_wall_time_ms",
            "channel_name",
            "queue_notice_claimed",
            "resumed_from",
        ] {
            map.remove(field);
        }
        if let Some(serde_json::Value::Array(sources)) =
            map.get_mut("source_message_queued_generations")
        {
            for source in sources.iter_mut().filter_map(|s| s.as_object_mut()) {
                source.remove("enqueued_at_epoch_us");
                source.remove("verified_human");
            }
        }
    }
    value
}

pub(super) fn digest(value: &impl serde::Serialize) -> String {
    use sha2::{Digest, Sha256};
    let bytes = serde_json::to_vec(value).expect("queue identity serializes");
    let hash = Sha256::digest(bytes);
    hash[..16].iter().map(|b| format!("{b:02x}")).collect()
}

pub(super) fn original_digest(original: &PendingQueueItem) -> String {
    digest(&canonical(original))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TicketStatus {
    Committed,
    Pending,
    Absent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExactTurn {
    pub attempt: String,
    pub(crate) turn: Option<serde_json::Value>,
}

impl ExactTurn {
    pub fn is(&self, attempt: &str, turn: Option<&serde_json::Value>) -> bool {
        self.attempt == attempt && self.turn.as_ref() == turn
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnBind {
    Armed(ExactTurn),
    NotArmed,
    Settled(ExactTurn),
    Unknown,
    Absent,
}

impl TurnBind {
    #[cfg(any(test, feature = "test-support"))]
    pub fn armed(&self) -> bool {
        matches!(self, Self::Armed(_))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn settled(&self) -> bool {
        matches!(self, Self::Settled(_))
    }
}

impl TicketStatus {
    pub fn committed(self) -> bool {
        self == Self::Committed
    }

    pub fn pending(self) -> bool {
        self == Self::Pending
    }
}

impl Custody {
    pub fn new(original: &PendingQueueItem) -> Self {
        Self {
            original: original.clone(),
            state: State::New,
            ticket: None,
        }
    }

    pub(crate) fn with_ticket(original: &PendingQueueItem, ticket: Ticket) -> Self {
        Self {
            ticket: Some(ticket),
            ..Self::new(original)
        }
    }

    pub fn advance(&mut self, owner: &mut Owner) -> Result<Admitted, AdmitError> {
        if let Some(ticket) = self.ticket.clone() {
            return self.advance_ticket(&ticket, owner, false, &[]);
        }
        match &self.state {
            State::Done => return Ok(Admitted::Duplicate),
            State::Pending(receipt, outcome) => {
                if let Err(error) = owner.recover() {
                    if owner.pending.is_none() {
                        self.state = State::New;
                        return Err(AdmitError::NotCommitted(error));
                    }
                    return Err(AdmitError::Pending);
                }
                if !owner.snapshot.admission_receipts.contains(receipt) {
                    if owner.pending.is_none() {
                        self.state = State::New;
                        return Err(AdmitError::NotCommitted("admission receipt absent".into()));
                    }
                    return Err(AdmitError::Pending);
                }
                let outcome = *outcome;
                self.state = State::Done;
                return Ok(outcome);
            }
            State::New => {}
        }
        let (next, outcome) = owner.fresh_candidate(&self.original, false, &[])?;
        let Some(mut next) = next else {
            self.state = State::Done;
            return Ok(outcome);
        };
        let receipt = format!(
            "{}:{}",
            owner.snapshot.admission_sequence.saturating_add(1),
            uuid::Uuid::new_v4()
        );
        let member = match outcome {
            Admitted::Queued => next.items.last().map(original_digest),
            Admitted::RetainedOpaque => Some(original_digest(&self.original)),
            Admitted::Duplicate => None,
        };
        if let Some(member) = member {
            next.unbound_admission_members
                .insert(receipt.clone(), member);
        }
        match owner.admit_commit(next, Some(receipt.clone())) {
            Ok(()) => {
                self.state = State::Done;
                Ok(outcome)
            }
            Err(AdmitError::Pending) => {
                self.state = State::Pending(receipt, outcome);
                Err(AdmitError::Pending)
            }
            Err(error) => Err(error),
        }
    }
}

impl Custody {
    fn advance_ticket(
        &mut self,
        ticket: &Ticket,
        owner: &mut Owner,
        history: bool,
        known_sources: &[u64],
    ) -> Result<Admitted, AdmitError> {
        let whole = original_digest(&self.original);
        let receipt = ticket.receipt_for(&whole);
        let prefix = ticket.prefix();
        let committed = owner.snapshot.ticket_receipt(&prefix);
        let candidate = owner
            .pending
            .as_ref()
            .and_then(|(_, next)| next.ticket_receipt(&prefix));
        if committed
            .into_iter()
            .chain(candidate)
            .any(|found| *found != receipt)
        {
            return Err(AdmitError::Conflict(
                "the ticket already names another original".into(),
            ));
        }
        let unsettled = committed.is_none() && owner.pending.is_some();
        if unsettled && owner.recover().is_err() && owner.pending.is_some() {
            return Err(AdmitError::Pending);
        }
        if owner.snapshot.knows_receipt(&receipt) {
            self.state = State::Done;
            return Ok(owner.acknowledge(&receipt).unwrap_or(Admitted::Duplicate));
        }
        let resend = self
            .original
            .source_message_queued_generations
            .iter()
            .find_map(|source| source.origin_id.as_deref());
        owner.unacknowledged.retain(|(r, _)| *r != receipt);
        if owner.resend_started(resend) {
            let admitted = owner.admit_resent(receipt, None)?;
            self.state = State::Done;
            return Ok(admitted);
        }
        let (next, outcome) = owner.fresh_candidate(&self.original, false, known_sources)?;
        let Some(mut next) = next else {
            return Err(AdmitError::SourceAlreadyKnown);
        };
        let _ = next.bind_admitted(&receipt, outcome, &whole);
        let moved = outcome == Admitted::Queued
            && !owner.replace_resent(&mut next, resend)
            && owner.place_by_message(&mut next, history);
        let result = owner.admit_commit(next, Some(receipt.clone()));
        if moved && matches!(result, Ok(()) | Err(AdmitError::Pending)) {
            owner.revoke_front();
            owner.held = None;
        }
        match result {
            Ok(()) => {
                self.state = State::Done;
                Ok(outcome)
            }
            Err(AdmitError::Pending) => {
                owner.unacknowledged.push((receipt, outcome));
                Err(AdmitError::Pending)
            }
            Err(error) => Err(error),
        }
    }
}

impl Owner {
    pub fn claim_queue_notice(
        &mut self,
        raw: &str,
        original: &PendingQueueItem,
    ) -> Result<bool, String> {
        let ticket = Ticket::new(raw)?;
        if self.exact_turn(&ticket, original)? != TurnBind::NotArmed {
            return Ok(false);
        }
        let receipt = ticket.receipt(original);
        let Some(index) = self.snapshot.queued_index(&receipt) else {
            return Ok(false);
        };
        let mut next = self.snapshot.clone();
        let item = &mut next.items[index];
        if item.queue_notice_claimed != Some(false) {
            return Ok(false);
        }
        item.queue_notice_claimed = Some(true);
        self.commit(next)?;
        Ok(true)
    }

    fn acknowledge(&mut self, receipt: &str) -> Option<Admitted> {
        let at = self.unacknowledged.iter().position(|(r, _)| r == receipt)?;
        Some(self.unacknowledged.remove(at).1)
    }

    pub(crate) fn ticket_original(&self, ticket: &Ticket) -> Option<PendingQueueItem> {
        let prefix = ticket.prefix();
        for snapshot in self.snapshots() {
            let Some(receipt) = snapshot.ticket_receipt(&prefix) else {
                continue;
            };
            if let Some(found) = snapshot
                .held_items()
                .find(|item| ticket.receipt(item) == *receipt)
            {
                return Some(found.clone());
            }
        }
        None
    }

    pub(crate) fn admission_status(&self, ticket: &Ticket) -> TicketStatus {
        let prefix = ticket.prefix();
        let names = |snapshot: &SnapshotV2| snapshot.ticket_receipt(&prefix).is_some();
        if names(&self.snapshot) {
            TicketStatus::Committed
        } else if (self.pending.as_ref()).is_some_and(|(_, next)| names(next)) {
            TicketStatus::Pending
        } else {
            TicketStatus::Absent
        }
    }

    pub(crate) fn exact_turn(
        &self,
        ticket: &Ticket,
        original: &PendingQueueItem,
    ) -> Result<TurnBind, String> {
        let receipt = ticket.receipt(original);
        let prefix = ticket.prefix();
        match self.snapshot.ticket_receipt(&prefix) {
            None => return Ok(TurnBind::Absent),
            Some(found) if *found != receipt => {
                return Err("the ticket names another original".into());
            }
            Some(_) => {}
        }
        let snapshot = &self.snapshot;
        let binds: Vec<_> = (snapshot.binds())
            .filter(|b| b.receipt == receipt)
            .collect();
        for bind in &binds {
            if let BindAt::Attempt { identity, attempt } = &bind.at
                && let Some(input) = snapshot.live_attempts().find(|i| {
                    i.attempt.as_ref() == Some(attempt)
                        && i.members().any(|m| sources::identity(m) == *identity)
                })
            {
                return Ok(match input.phase {
                    HeadPhase::MayHaveSent | HeadPhase::Unknown => TurnBind::Armed(ExactTurn {
                        attempt: attempt.nonce.clone(),
                        turn: input.resolved_source.clone(),
                    }),
                    HeadPhase::Reserved => TurnBind::NotArmed,
                });
            }
        }
        let held = binds.iter().any(|bind| match &bind.at {
            BindAt::Queued { .. } => snapshot.queued_index(&receipt).is_some(),
            BindAt::Opaque => {
                snapshot.unattempted_retention(&receipt).is_some()
                    || snapshot.retained_inputs.iter().any(|r| {
                        let legacy_unsent =
                            matches!(r.disposition, Some(RetainedDisposition::OpaqueUnsent))
                                || (r.input.attempt.is_none()
                                    && matches!(&r.reason, RetainedReason::Rejected { reason, .. }
                                if reason.starts_with("start_rejected: ")));
                        legacy_unsent && ticket.receipt(&r.input.original) == receipt
                    })
            }
            _ => false,
        });
        if held {
            return Ok(TurnBind::NotArmed);
        }
        Ok(binds
            .iter()
            .find_map(|bind| match &bind.at {
                BindAt::Settled {
                    attempt, source, ..
                } => Some(TurnBind::Settled(ExactTurn {
                    attempt: attempt.clone(),
                    turn: source.clone(),
                })),
                _ => None,
            })
            .unwrap_or(TurnBind::Unknown))
    }
}

impl PendingQueueItem {
    pub(super) fn matching_queued_binds(&self) -> impl Iterator<Item = &AdmissionBind> {
        let digest = original_digest(self);
        self.entry
            .binds
            .iter()
            .filter(move |bind| matches!(&bind.at, BindAt::Queued { item } if *item == digest))
    }
}

impl AdmissionBind {
    pub(super) fn for_attempt(&self, wanted: &AttemptIdentity) -> bool {
        matches!(&self.at, BindAt::Attempt { attempt, .. } if attempt == wanted)
    }

    pub(super) fn execution(&self) -> Option<&serde_json::Value> {
        self.context.as_ref()?.execution.as_ref()
    }
}

impl SnapshotV2 {
    pub(super) fn queued_index(&self, receipt: &str) -> Option<usize> {
        self.items.iter().position(|queued| {
            queued.entry.binds.iter().any(|bind| {
                bind.receipt == receipt
                    && matches!(&bind.at, BindAt::Queued { item } if *item == original_digest(queued))
            })
        })
    }

    pub(crate) fn closes_opaque_bind(&self, receipt: &str) -> bool {
        self.unattempted_retention(receipt)
            .is_some_and(|entry| !entry.owed_to_owner())
    }

    fn unattempted_retention(&self, receipt: &str) -> Option<&RetainedInput> {
        let (name, _) = receipt.strip_prefix("tk:")?.split_once(':')?;
        let ticket = Ticket::new(name).ok()?;
        let mut matches = self
            .retained_inputs
            .iter()
            .filter(|row| ticket.receipt(&row.input.original) == receipt);
        let row = matches.next()?;
        let input = &row.input;
        (matches.next().is_none()
            && matches!(row.reason, RetainedReason::Rejected { .. })
            && matches!(
                row.disposition,
                Some(RetainedDisposition::KnownNotSent | RetainedDisposition::OpaqueUnsent)
            )
            && input.phase == HeadPhase::Reserved
            && input.attempt.is_none()
            && input.legacy_attempt.is_none()
            && input.payload.is_none()
            && input.confirmation_deadline_ms.is_none()
            && input.resolved_source.is_none()
            && input.identity == sources::identity(&input.original))
        .then_some(row)
    }

    fn bind_admitted(
        &mut self,
        receipt: &str,
        outcome: Admitted,
        whole: &str,
    ) -> Option<&mut AdmissionBind> {
        let (binds, at) = match outcome {
            Admitted::Queued => {
                let queued = self.items.last_mut().expect("admitted item is queued");
                let item = original_digest(queued);
                if item != whole {
                    self.unbound_admission_members
                        .insert(receipt.to_owned(), item);
                    return None;
                }
                (&mut queued.entry.binds, BindAt::Queued { item })
            }
            Admitted::RetainedOpaque => (&mut self.admission_binds, BindAt::Opaque),
            Admitted::Duplicate => return None,
        };
        binds.push(AdmissionBind {
            receipt: receipt.to_owned(),
            at,
            context: None,
        });
        binds.last_mut()
    }

    pub(super) fn retain_unattempted(&mut self, count: usize) {
        for _ in 0..count {
            self.replace_queued(0, None);
        }
    }

    pub(super) fn replace_queued(&mut self, index: usize, rest: Option<PendingQueueItem>) {
        let gone = self.items.remove(index);
        let Some(rest) = rest else {
            self.admission_binds
                .extend(gone.entry.binds.into_iter().map(|bind| AdmissionBind {
                    at: BindAt::Opaque,
                    ..bind
                }));
            return;
        };
        let (before, after) = (original_digest(&gone), original_digest(&rest));
        for member in self.unbound_admission_members.values_mut() {
            if *member == before {
                member.clone_from(&after);
            }
        }
        for bind in gone.entry.binds {
            self.unbound_admission_members
                .insert(bind.receipt, after.clone());
        }
        self.items.insert(index, rest);
    }

    pub(super) fn drop_attempt_binds(&mut self, gone: &AttemptIdentity) {
        self.admission_binds.retain(|bind| !bind.for_attempt(gone));
    }

    pub(super) fn bind_reserved(&mut self) {
        let Some(head) = &self.head_injection else {
            return;
        };
        let Some(attempt) = head.attempt.clone() else {
            return;
        };
        let live: Vec<(QueueIdentity, AttemptIdentity)> = (self.retained_inputs.iter())
            .flat_map(|r| {
                let attempt = r.input.attempt.clone();
                r.input
                    .members()
                    .filter_map(move |m| Some((sources::identity(m), attempt.clone()?)))
            })
            .collect();
        self.admission_binds.retain(|b| match &b.at {
            BindAt::Attempt { identity, attempt } => {
                live.contains(&(identity.clone(), attempt.clone()))
            }
            _ => true,
        });
        for (entry, member) in self.items.iter().zip(head.members()) {
            let digest = original_digest(entry);
            for bind in &entry.entry.binds {
                if matches!(&bind.at, BindAt::Queued { item } if *item == digest) {
                    self.admission_binds.push(AdmissionBind {
                        at: BindAt::Attempt {
                            identity: sources::identity(member),
                            attempt: attempt.clone(),
                        },
                        ..bind.clone()
                    });
                }
            }
        }
    }
}

impl SnapshotV2 {
    fn known_receipts(&self) -> impl Iterator<Item = &String> {
        self.admission_receipts
            .iter()
            .chain(self.binds().map(|bind| &bind.receipt))
            .chain(self.routine_withdrawals.keys())
    }

    fn knows_receipt(&self, receipt: &str) -> bool {
        self.known_receipts().any(|known| known == receipt)
    }

    fn ticket_receipt(&self, prefix: &str) -> Option<&String> {
        self.known_receipts()
            .find(|known| known.starts_with(prefix))
    }

    pub(super) fn rebind_queued(&mut self, released: &InputAttempt) {
        let attempt = released.attempt.as_ref();
        let live = self.head_injection.as_ref().and_then(|h| h.attempt.clone());
        let contexts: Vec<(String, AdmissionContext)> = (self.binds())
            .filter_map(|b| Some((b.receipt.clone(), b.context.clone()?)))
            .collect();
        let bound_receipts = self.binds().map(|bind| &bind.receipt);
        let mut seen = std::collections::HashSet::new();
        let mut free: Vec<String> = self
            .admission_receipts
            .iter()
            .chain(bound_receipts)
            .filter(|r| r.starts_with("tk:") && seen.insert(*r))
            .cloned()
            .collect();
        for entry in &mut self.items {
            entry.entry.binds.clear();
        }
        self.admission_binds.retain(|b| match &b.at {
            BindAt::Slot { .. } => false,
            BindAt::Attempt { attempt: bound, .. } => Some(bound) != attempt,
            _ => true,
        });
        let bound: Vec<&String> = (self.admission_binds.iter())
            .filter(|b| !matches!(&b.at, BindAt::Attempt { attempt: a, .. } if Some(a) == live.as_ref()))
            .map(|b| &b.receipt)
            .collect();
        free.retain(|r| !bound.contains(&r) && !self.routine_withdrawals.contains_key(r));
        for queued in &mut self.items {
            let item = original_digest(queued);
            let suffix = format!(":{item}");
            while let Some(at) = free.iter().position(|r| r.ends_with(&suffix)) {
                let receipt = free.remove(at);
                let context = (contexts.iter())
                    .find(|(r, _)| *r == receipt)
                    .map(|(_, c)| c.clone());
                let at = BindAt::Queued { item: item.clone() };
                queued.entry.binds.push(AdmissionBind {
                    receipt,
                    at,
                    context,
                });
            }
        }
    }
}

pub(super) fn without_sources(
    original: &PendingQueueItem,
    gone: &[u64],
) -> Option<PendingQueueItem> {
    use super::super::super::{SourceMessageTextSegment, join_source_text_segments};
    let joined = |item: &PendingQueueItem| {
        let segments: Vec<_> = item
            .source_text_segments
            .iter()
            .map(|s| {
                SourceMessageTextSegment::new(
                    crate::domain::ids::MessageId::new(s.message_id),
                    s.text.clone(),
                )
            })
            .collect();
        join_source_text_segments(&segments)
    };
    let ids = sources::identity(original).sources;
    let exact = original.reply_context.is_none()
        && original.pending_uploads.is_empty()
        && (ids.iter().map(|id| id.message_id))
            .eq(original.source_text_segments.iter().map(|s| s.message_id))
        && original.text == joined(original);
    let first = ids.iter().find(|s| !gone.contains(&s.message_id))?;
    if !exact {
        return None;
    }
    let mut part = original.clone();
    part.entry = Default::default();
    part.message_id = first.message_id;
    part.queued_generation = first.queued_generation;
    part.source_message_ids = (ids.iter().map(|s| s.message_id))
        .filter(|id| !gone.contains(id))
        .collect();
    part.source_text_segments
        .retain(|s| !gone.contains(&s.message_id));
    part.source_message_queued_generations
        .retain(|s| !gone.contains(&s.message_id));
    part.text = joined(&part);
    Some(part)
}

pub(super) fn same_original(a: &PendingQueueItem, b: &PendingQueueItem) -> bool {
    canonical(a) == canonical(b)
}

pub(super) fn settle_binds(snapshot: &mut SnapshotV2, key: &AttemptRef, now: u64) {
    let input = snapshot.live_attempts().find(|input| key.matches(input));
    let source = input.and_then(|input| input.resolved_source.clone());
    let members: Vec<QueueIdentity> = input
        .map(|input| input.members().map(sources::identity).collect())
        .unwrap_or_default();
    super::effort_continue::submitted(snapshot, &members);
    for bind in &mut snapshot.admission_binds {
        if let BindAt::Attempt { identity, attempt } = &bind.at
            && members.contains(identity)
            && *attempt == key.attempt
        {
            bind.at = BindAt::Settled {
                attempt: key.attempt.nonce.clone(),
                source: source.clone(),
                settled_at_ms: now,
            };
        }
    }
}

pub(super) fn settle_handed_off(snapshot: &mut SnapshotV2, taken: usize, now: u64) {
    for item in &mut snapshot.items[..taken] {
        for mut bind in std::mem::take(&mut item.entry.binds) {
            bind.at = BindAt::Settled {
                attempt: "handed_off".into(),
                source: None,
                settled_at_ms: now,
            };
            snapshot.admission_binds.push(bind);
        }
        (snapshot.closed.0).push(ClosedEntry::Terminal(TerminalIdentity {
            identity: sources::identity(item),
            settled_at_ms: now,
            native_attempt: None,
        }));
    }
}

pub(super) fn expire_binds(snapshot: &mut SnapshotV2, now: u64) {
    snapshot.admission_binds.retain(|b| match b.at {
        BindAt::Settled { settled_at_ms, .. } => now.saturating_sub(settled_at_ms) < 86_400_000,
        _ => true,
    });
}

impl Owner {
    pub fn return_handed_off(
        &mut self,
        message: u64,
        resumed: Option<u64>,
        rebuild: impl FnOnce(&serde_json::Value, u64) -> Result<PendingQueueItem, String>,
    ) -> Result<u64, String> {
        if crate::domain::human_input::is_discord_key(message) || message == 0 {
            return Err("expected a synthetic handoff".into());
        }
        if self.pending.is_some() {
            self.recover()?;
        }
        let queue = &self.snapshot;
        let bind = {
            let mut matches = queue.binds().filter(|bind| {
                bind.execution()
                    .and_then(|context| context["turn_id"].as_str())
                    .and_then(|id| id.rsplit(':').next()?.parse::<u64>().ok())
                    == Some(message)
            });
            let (Some(bind), None) = (matches.next(), matches.next()) else {
                return Err("joined source needs exactly one stored admission".into());
            };
            bind
        };
        let (raw, _) = bind
            .receipt
            .strip_prefix("tk:")
            .and_then(|r| r.split_once(':'))
            .ok_or("missing stored ticket")?;
        let ticket = Ticket::new(raw)?;
        let context = bind.context.as_ref().ok_or("missing execution context")?;
        let queued = queue.queued_index(&bind.receipt);
        let generation = queued
            .map(|i| queue.items[i].queued_generation)
            .or(context.settled_generation)
            .ok_or("missing admission generation")?;
        let mut item = rebuild(bind.execution().ok_or("missing execution")?, generation)?;
        if item.message_id != message || ticket.receipt(&item) != bind.receipt {
            return Err("joined source differs from the ticket original".into());
        }
        let mut next = queue.clone();
        if let Some(index) = queued {
            if index == 0 && self.front_outstanding() {
                return Err("joined input is still leaving the queue".into());
            }
            if next.items[index].resumed_from == resumed {
                return Ok(generation);
            }
            next.items[index].resumed_from = resumed;
        } else {
            let BindAt::Settled {
                attempt,
                settled_at_ms,
                source: None,
            } = &bind.at
            else {
                return Err("joined input was not handed off".into());
            };
            if attempt != "handed_off" || self.input_location(message) != InputLocation::Left {
                return Err("joined input has another owner".into());
            }
            if next.items.len() >= 30 {
                return Err(AdmitError::Full.into());
            }
            let identity = sources::identity(&item);
            let closed = next
                .closed
                .0
                .iter()
                .position(|entry| {
                    matches!(entry,
                        ClosedEntry::Terminal(t) if t.identity == identity &&
                        t.settled_at_ms == *settled_at_ms && t.native_attempt.is_none()
                    )
                })
                .ok_or("missing terminal for joined handoff")?;
            let index = next
                .admission_binds
                .iter()
                .position(|b| b.receipt == bind.receipt)
                .ok_or("missing handoff bind")?;
            next.closed.0.remove(closed);
            let mut returned = next.admission_binds.remove(index);
            let context = returned.context.as_mut().ok_or("missing handoff context")?;
            context.original = Some(canonical(&item));
            context.settled_generation = None;
            returned.at = BindAt::Queued {
                item: original_digest(&item),
            };
            item.entry.binds.push(returned);
            item.resumed_from = resumed;
            next.push_item(item);
        }
        self.commit(next)?;
        Ok(generation)
    }

    pub(super) fn admit_commit(
        &mut self,
        mut next: SnapshotV2,
        receipt: Option<String>,
    ) -> Result<(), AdmitError> {
        next.admission_sequence = next
            .admission_sequence
            .checked_add(1)
            .ok_or_else(|| AdmitError::NotCommitted("admission sequence exhausted".into()))?;
        if let Some(receipt) = receipt {
            next.admission_receipts.push(receipt);
        }
        self.commit(next).map_err(|error| {
            if self.pending.is_some() {
                AdmitError::Pending
            } else if self.confirms_unpublished() {
                AdmitError::Unpublished(error)
            } else {
                AdmitError::NotCommitted(error)
            }
        })
    }

    fn resend_started(&self, origin: Option<&str>) -> bool {
        let Some((message, retained)) =
            origin.and_then(crate::domain::human_input::resent_original)
        else {
            return false;
        };
        let names = |item: &PendingQueueItem| {
            item.message_id == message || item.source_message_ids.contains(&message)
        };
        let snapshot = &self.snapshot;
        let fronts = self.front_grant.iter().chain(&self.front_claim);
        let heads = snapshot.head_injection.iter();
        fronts.map(|front| &front.1).any(names)
            || self.claimed_followers.iter().any(names)
            || heads.flat_map(|head| head.members()).any(names)
            || retained
                && snapshot.closed.terminals().any(|t| {
                    let mut sources = t.identity.sources.iter();
                    t.identity.primary == message || sources.any(|s| s.message_id == message)
                })
    }

    fn admit_resent(
        &mut self,
        receipt: String,
        context: Option<super::super::v2_types::AdmissionContext>,
    ) -> Result<Admitted, AdmitError> {
        let mut next = self.snapshot.clone();
        next.admission_binds.push(AdmissionBind {
            receipt: receipt.clone(),
            at: BindAt::Settled {
                attempt: "resent".into(),
                source: None,
                settled_at_ms: chrono::Utc::now().timestamp_millis().max(0) as u64,
            },
            context,
        });
        let admitted = self.admit_commit(next, Some(receipt.clone()));
        if matches!(admitted, Err(AdmitError::Pending)) {
            self.unacknowledged.push((receipt, Admitted::Duplicate));
        }
        admitted.map(|()| Admitted::Duplicate)
    }

    fn replace_resent(&self, next: &mut SnapshotV2, origin: Option<&str>) -> bool {
        let Some((message, _)) = origin.and_then(crate::domain::human_input::resent_original)
        else {
            return false;
        };
        let protected = self.protected_unit();
        let waiting = next.items[..next.items.len() - 1].iter().skip(protected);
        let Some(at) = waiting
            .into_iter()
            .position(|item| item.message_id == message && item.source_message_ids.len() <= 1)
        else {
            return false;
        };
        next.take_cancelled(protected + at);
        next.items[protected + at..].rotate_right(1);
        let replacement = next.items[protected + at].message_id;
        for notice in &mut next.setup_notices {
            if !notice.delivered && notice.watching == message {
                notice.watching = replacement;
            }
        }
        true
    }

    fn fresh_candidate(
        &self,
        original: &PendingQueueItem,
        continuation: bool,
        known_sources: &[u64],
    ) -> Result<(Option<SnapshotV2>, Admitted), AdmitError> {
        if self.pending.is_some() {
            return Err(AdmitError::NotCommitted("owner recovery required".into()));
        }
        let mut fresh = original.clone();
        fresh.entry = Default::default();
        let ids = sources::identity(original).sources;
        let known: Vec<_> = ids
            .iter()
            .filter(|source| {
                let mut probe = original.clone();
                probe.message_id = source.message_id;
                probe.source_message_ids = vec![source.message_id];
                known_sources.contains(&source.message_id) || self.fenced(&probe)
            })
            .map(|s| s.message_id)
            .collect();
        if !known.is_empty() && known.len() == ids.len() {
            return Ok((None, Admitted::Duplicate));
        }
        let mut next = self.snapshot.clone();
        if !known.is_empty() {
            let Some(part) = without_sources(original, &known) else {
                next.retained_inputs
                    .push(RetainedInput::opaque_unsent(original));
                return Ok((Some(next), Admitted::RetainedOpaque));
            };
            fresh = part;
        }
        let capacity = if continuation { 31 } else { 30 };
        if next.items.len() >= capacity {
            return Err(AdmitError::Full);
        }
        next.push_item(fresh);
        Ok((Some(next), Admitted::Queued))
    }
}

impl super::super::super::ChannelMailboxHandle {
    #[cfg(any(test, feature = "test-support"))]
    pub async fn v2_admit(&self, custody: Arc<Mutex<Custody>>) -> Result<Admitted, AdmitError> {
        self.v2_request(move |slot| {
            let mut custody = custody.lock().map_err(|_| "admission custody poisoned")?;
            Ok(match slot.as_mut() {
                Some(owner) => custody.advance(owner),
                None => Err(AdmitError::NotCommitted("V2 not adopted".into())),
            })
        })
        .await
        .map_err(|_| AdmitError::Pending)?
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn v2_admit_ticket(
        &self,
        original: PendingQueueItem,
        ticket: String,
    ) -> Result<Admitted, AdmitError> {
        let ticket = Ticket::new(&ticket).map_err(AdmitError::NotCommitted)?;
        if original.queued_generation == 0 {
            return Err(AdmitError::NotCommitted(
                "the original's queued generation is unsettled".into(),
            ));
        }
        let custody = Custody::with_ticket(&original, ticket);
        self.v2_admit(Arc::new(Mutex::new(custody))).await
    }

    pub async fn v2_resume_ticket_at_head(
        &self,
        original: PendingQueueItem,
        ticket: String,
        same_input: fn(&PendingQueueItem, &PendingQueueItem) -> bool,
        history: bool,
        observed: Option<crate::services::turn_orchestrator::ClaimObservation>,
    ) -> Result<(Admitted, PendingQueueItem, bool, Option<InputLocation>), AdmitError> {
        let ticket = Ticket::new(&ticket).map_err(AdmitError::NotCommitted)?;
        self.own_turn(move |state| {
            let Some(owner) = state.queued_head.v2.as_mut() else {
                return Ok(Err(AdmitError::NotCommitted("V2 not adopted".into())));
            };
            let mut active = Vec::new();
            let chosen = match owner.ticket_original(&ticket) {
                Some(stored) if same_input(&stored, &original) => stored,
                Some(_) => {
                    return Ok(Err(AdmitError::Conflict(
                        "another input names the ticket".into(),
                    )));
                }
                None if original.queued_generation == 0 => {
                    let unsettled = "the original's queued generation is unsettled";
                    return Ok(Err(AdmitError::NotCommitted(unsettled.into())));
                }
                None => {
                    let sources = sources::identity(&original).sources;
                    let ids: Vec<_> = sources.iter().map(|source| crate::domain::ids::MessageId::new(source.message_id)).collect();
                    let known = owner.admission_status(&ticket);
                    if !known.committed() && !known.pending() {
                        if state.remint_fence.refuses_discarded(&ids) {
                            return Ok(Err(AdmitError::DiscardedByClear));
                        }
                        if observed.is_some_and(|observed| state.claim_log.claimed_since(observed, &ids)) {
                            return Ok(Err(AdmitError::ClaimedSinceObservation));
                        }
                        active.extend(ids.iter().filter(|id| state.active_user_message_id == Some(**id)
                            || state.active_absorbed_source_ids.contains(id)).map(|id| id.get()));
                    }
                    original
                }
            };
            let admitted = Custody::new(&chosen).advance_ticket(&ticket, owner, history, &active);
            let admitted = match admitted {
                Err(AdmitError::SourceAlreadyKnown) if active.is_empty() => Ok(Admitted::Duplicate),
                Err(AdmitError::SourceAlreadyKnown) => Err(AdmitError::ClaimedSinceObservation),
                other => other,
            };
            Ok(admitted.map(|admitted| {
                let opened = admitted == Admitted::Queued
                    && owner.snapshot.head_injection.is_none()
                    && matches!(owner.snapshot.items.as_slice(), [head] if head.message_id == chosen.message_id);
                let location = match admitted {
                    Admitted::Queued => None,
                    Admitted::RetainedOpaque => Some(InputLocation::Held),
                    Admitted::Duplicate => Some(owner.duplicate_location(chosen.message_id)),
                };
                (admitted, chosen, opened, location)
            }))
        })
        .await
        .map_err(|_| AdmitError::Pending)?
    }

    pub async fn v2_admission_status(&self, ticket: String) -> Result<TicketStatus, String> {
        let ticket = Ticket::new(&ticket)?;
        self.v2_request(move |slot| {
            let owner = slot.as_ref().ok_or("V2 not adopted")?;
            Ok(owner.admission_status(&ticket))
        })
        .await
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn v2_arm_head_for_tests(&self, nonce: &str) -> Result<(), String> {
        self.v2_reserve_head_for_tests(nonce, true).await
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn v2_reserve_head_for_tests(&self, nonce: &str, arm: bool) -> Result<(), String> {
        use super::super::v2_types::{
            AttemptIdentity, AttemptSource, PreparedPayload, TargetIdentity,
        };
        let nonce = nonce.to_string();
        self.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            let attempt = AttemptIdentity {
                nonce,
                provider: "claude".into(),
                target: TargetIdentity {
                    host: "tmux".into(),
                    owner: "owner-pane".into(),
                    root: "/test".into(),
                    execution_nonce: "execution".into(),
                },
                source: AttemptSource::Existing {
                    session_id: "native".into(),
                    transcript: "/test/transcript".into(),
                    file: [1, 2],
                    offset: 0,
                },
            };
            let payload = PreparedPayload {
                frame: "frame".into(),
                digest: "digest".into(),
                attribution: serde_json::json!({}),
                followers: Vec::new(),
            };
            let key = match owner.active_attempt() {
                Ok(key) => key,
                Err(_) => owner.reserve(attempt, payload)?,
            };
            if arm {
                drop(owner.arm(&key, 0)?);
            }
            Ok(())
        })
        .await
    }
}

impl Owner {
    pub(super) fn context_in<'a>(
        snapshot: &'a SnapshotV2,
        receipt: &str,
    ) -> Option<&'a super::super::v2_types::AdmissionContext> {
        snapshot.binds().find_map(|b| {
            (b.receipt == receipt)
                .then_some(b.context.as_ref())
                .flatten()
        })
    }

    pub(crate) fn admit_with_context(
        &mut self,
        original: &PendingQueueItem,
        ticket: Ticket,
        execution: serde_json::Value,
    ) -> Result<Admitted, AdmitError> {
        let continuation = ChannelMailboxHandle::effort_input(Some(&execution));
        if continuation
            && let Some(outcome) = self.check_effort_admission(original, &ticket, &execution)?
        {
            return Ok(outcome);
        }
        let canonical = canonical(original);
        let whole = digest(&canonical);
        let receipt = ticket.receipt_for(&whole);
        let mut execution = execution;
        if execution["metadata"]["imessage_channel"].is_object() {
            let busy = self.snapshots().find_map(|snap| {
                let saved = Self::context_in(snap, &receipt)?.execution.as_ref()?;
                saved.pointer("/metadata/imessage_channel/busy")?.as_bool()
            });
            if let Some(busy) = busy {
                execution["metadata"]["imessage_channel"]["busy"] = busy.into();
            }
        }
        let expected = super::super::v2_types::AdmissionContext {
            original: Some(canonical),
            settled_generation: None,
            execution: Some(execution),
        };
        let prefix = ticket.prefix();
        for snapshot in self.snapshots() {
            if snapshot.ticket_receipt(&prefix).is_some()
                && (!snapshot.knows_receipt(&receipt)
                    || !Self::context_in(snapshot, &receipt).is_some_and(|saved| {
                        saved == &expected
                            || (saved.settled_generation == Some(original.queued_generation)
                                && saved.execution == expected.execution)
                    }))
            {
                return Err(AdmitError::Conflict(
                    "ticket original or execution context differs".into(),
                ));
            }
        }
        if self.pending.is_some() && self.recover().is_err() && self.pending.is_some() {
            return Err(AdmitError::Pending);
        }
        if self.snapshot.knows_receipt(&receipt) {
            return Custody::with_ticket(original, ticket).advance(self);
        }
        let resend = crate::services::agents::origin_metadata::metadata_origin_id(
            expected
                .execution
                .as_ref()
                .and_then(|context| context.get("metadata")),
        );
        if self.resend_started(resend.as_deref()) {
            return self.admit_resent(receipt, Some(expected));
        }
        let seed = ChannelMailboxHandle::restart_seed_input(expected.execution.as_ref());
        if seed && let Some(joined) = self.join_seed(&ticket)? {
            return Ok(joined);
        }
        let (next, outcome) = self.fresh_candidate(original, continuation || seed, &[])?;
        let Some(mut next) = next else {
            return Err(AdmitError::SourceAlreadyKnown);
        };
        let bind = next
            .bind_admitted(&receipt, outcome, &whole)
            .ok_or_else(|| AdmitError::NotCommitted("admission bind absent".into()))?;
        bind.context = Some(expected);
        if outcome == Admitted::Queued {
            self.replace_resent(&mut next, resend.as_deref());
        }
        if continuation {
            next.items.rotate_right(1);
        }
        let placed = seed.then(|| self.place_seed(&mut next));
        match self.admit_commit(next, Some(receipt.clone())) {
            Err(AdmitError::Pending) => {
                self.unacknowledged.push((receipt, outcome));
                Err(AdmitError::Pending)
            }
            Ok(()) => {
                placed.into_iter().for_each(|at| self.seed_placed(at));
                Ok(outcome)
            }
            Err(error) => Err(error),
        }
    }
}

mod context;
#[cfg(test)]
mod context_tests;
pub(crate) mod restart_seed;

#[cfg(all(test, unix))]
pub(crate) mod tests;
