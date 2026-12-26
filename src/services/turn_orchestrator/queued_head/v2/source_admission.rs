//! A caller keeps custody until its exact candidate is confirmed, including synthetic inputs.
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
    /// The ticket already names another original; nothing is admitted under it.
    Conflict(String),
    /// Its sources were admitted earlier without this ticket, so the ticket names nothing.
    SourceAlreadyKnown,
}

impl AdmitError {
    /// An uncertain publish: neither accepted nor refused, so the caller keeps the same ticket.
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

/// A caller's stable admission name, fixed before it records its own intent; its receipt also
/// carries a digest of the original, so one ticket never names two originals.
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

    /// The ticket a queue input derives from its sources, so its retries name one admission.
    pub(super) fn of_sources(original: &PendingQueueItem) -> Self {
        Self(format!("src-{}", digest(&sources::identity(original))))
    }

    fn prefix(&self) -> String {
        format!("tk:{}:", self.0)
    }

    pub(super) fn receipt(&self, original: &PendingQueueItem) -> String {
        self.receipt_for(&canonical(original))
    }

    /// The receipt naming this ticket and one canonical original.
    fn receipt_for(&self, canonical: &serde_json::Value) -> String {
        format!("{}{}", self.prefix(), digest(canonical))
    }
}

/// The original without retry times, diagnostics or queue notice bookkeeping.
/// Every other field, including one added later, changes what runs and so names another original.
pub(super) fn canonical(original: &PendingQueueItem) -> serde_json::Value {
    let mut value = serde_json::to_value(original).expect("queue item serializes");
    if let Some(map) = value.as_object_mut() {
        for field in [
            "created_at_wall_time_ms",
            "channel_name",
            "queue_notice_claimed",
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

/// What the owner holds for a ticket, read without recovery or commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TicketStatus {
    Committed,
    /// Only an unconfirmed publish names it.
    Pending,
    Absent,
}

/// An attempt for an admitted original and the native source it was bound to, if any.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExactTurn {
    pub attempt: String,
    pub(crate) turn: Option<serde_json::Value>,
}

impl ExactTurn {
    /// Whether an actual bind names this attempt and this source.
    pub fn is(&self, attempt: &str, turn: Option<&serde_json::Value>) -> bool {
        self.attempt == attempt && self.turn.as_ref() == turn
    }
}

/// Where a committed ticket's original stands in the owner; each case has one meaning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnBind {
    /// An attempt may have sent it; an actual bind must name this turn.
    Armed(ExactTurn),
    /// Queued, reserved, or retained as proven or opaque unsent.
    NotArmed,
    /// Delivered under this turn.
    Settled(ExactTurn),
    /// Committed, but the owner no longer keeps a record of it; never re-issue.
    Unknown,
    /// The owner has no receipt or other evidence for this ticket. An older committed admission
    /// can reach this state after its cache entry and bind are gone.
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

    /// Custody whose receipt is the caller's ticket: a retry, or a restart that re-adopted the
    /// owner, finds the receipt before any second admission.
    pub(crate) fn with_ticket(original: &PendingQueueItem, ticket: Ticket) -> Self {
        Self {
            ticket: Some(ticket),
            ..Self::new(original)
        }
    }

    /// Re-entry for a ticket last reported Pending; the same lookup runs before any admission.
    pub(crate) fn resume(original: &PendingQueueItem, ticket: Ticket) -> Self {
        Self::with_ticket(original, ticket)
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
        let receipt = ticket.receipt(&self.original);
        let prefix = ticket.prefix();
        let named = |snapshot: &SnapshotV2| snapshot.ticket_receipt(&prefix).cloned();
        // Read before any recovery: a refusal leaves the snapshot and the candidate as they were.
        let committed = named(&owner.snapshot);
        let candidate = (owner.pending.as_ref()).and_then(|(_, next)| named(next));
        if [&committed, &candidate]
            .into_iter()
            .flatten()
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
        owner.unacknowledged.retain(|(r, _)| *r != receipt);
        let (next, outcome) = owner.fresh_candidate(&self.original, false, known_sources)?;
        let Some(mut next) = next else {
            return Err(AdmitError::SourceAlreadyKnown);
        };
        next.bind_admitted(&receipt, outcome, &digest(&canonical(&self.original)));
        let moved = outcome == Admitted::Queued && owner.place_by_message(&mut next, history);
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
    /// Claims the queued ticket's notice durably before any HTTP request, in this actor turn.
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
        let index = self.snapshot.queued_index(&receipt);
        let Some(index) = index else { return Ok(false) };
        let mut next = self.snapshot.clone();
        let Some(item) = next.items.get_mut(index) else {
            return Ok(false);
        };
        if item.queue_notice_claimed != Some(false) {
            return Ok(false);
        }
        item.queue_notice_claimed = Some(true);
        self.commit(next)?;
        Ok(true)
    }

    /// The outcome of an admission this owner committed while its caller saw Pending; acknowledged
    /// once, after which the same ticket is a duplicate.
    fn acknowledge(&mut self, receipt: &str) -> Option<Admitted> {
        let at = self.unacknowledged.iter().position(|(r, _)| r == receipt)?;
        Some(self.unacknowledged.remove(at).1)
    }

    /// The original an admission under `ticket` holds, read from the committed snapshot and then
    /// the unconfirmed candidate, so a recovery re-enters that exact original.
    pub(crate) fn ticket_original(&self, ticket: &Ticket) -> Option<PendingQueueItem> {
        let prefix = ticket.prefix();
        let candidate = self.pending.as_ref().map(|(_, next)| next);
        for snapshot in std::iter::once(&self.snapshot).chain(candidate) {
            let Some(receipt) = snapshot.ticket_receipt(&prefix) else {
                continue;
            };
            let inputs = snapshot.head_injection.iter();
            let inputs = inputs.chain(snapshot.retained_inputs.iter().map(|r| &r.input));
            let mut held = snapshot
                .items
                .iter()
                .chain(inputs.flat_map(|i| i.members()));
            if let Some(found) = held.find(|item| ticket.receipt(item) == *receipt) {
                return Some(found.clone());
            }
        }
        None
    }

    /// Where `ticket` stands, read from the committed snapshot and the unconfirmed candidate only.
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

    /// Where the ticket's committed original stands, followed through the binds its admission left.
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
        let live = || {
            let retained = snapshot.retained_inputs.iter().map(|r| &r.input);
            snapshot.head_injection.iter().chain(retained)
        };
        for bind in &binds {
            if let BindAt::Attempt { identity, attempt } = &bind.at
                && let Some(input) = live().find(|i| {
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

impl SnapshotV2 {
    pub(super) fn queued_index(&self, receipt: &str) -> Option<usize> {
        self.items.iter().position(|queued| {
            queued.entry.binds.iter().any(|bind| {
                bind.receipt == receipt
                    && matches!(&bind.at, BindAt::Queued { item } if *item == original_digest(queued))
            })
        })
    }

    pub(super) fn queued_digest(&self, index: usize) -> Option<String> {
        self.items.get(index).map(original_digest)
    }

    pub(crate) fn closes_opaque_bind(&self, receipt: &str) -> bool {
        self.unattempted_retention(receipt)
            .is_some_and(|entry| !entry.owed_to_owner())
    }

    /// An opaque bind can recover its original only through the full admission receipt.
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

    /// Binds the admitted input only when it is the whole original: a partitioned admission queues
    /// a part, so no attempt of that part ever stands for the original.
    fn bind_admitted(&mut self, receipt: &str, outcome: Admitted, whole: &str) {
        let at = match outcome {
            Admitted::Queued => {
                let index = self.items.len() - 1;
                let item = self.queued_digest(index).expect("admitted item is queued");
                if item != whole {
                    self.unbound_admission_members
                        .insert(receipt.to_owned(), item);
                    return;
                }
                BindAt::Queued { item }
            }
            Admitted::RetainedOpaque => BindAt::Opaque,
            Admitted::Duplicate => return,
        };
        let receipt = receipt.to_string();
        let bind = AdmissionBind {
            receipt,
            at,
            context: None,
        };
        if outcome == Admitted::Queued {
            self.items
                .last_mut()
                .expect("admitted item")
                .entry
                .binds
                .push(bind);
        } else {
            self.admission_binds.push(bind);
        }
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
        (self.admission_binds)
            .retain(|b| !matches!(&b.at, BindAt::Attempt { attempt, .. } if attempt == gone));
    }

    /// Carries every reserved member's queued bind to the one attempt in this same transition;
    /// attempts no input holds are dropped.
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
    /// Binds and withdrawal seals can still name a ticket after its cache entry expires.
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

    /// After queue items moved, every ticket receipt whose original is queued binds to the first
    /// slot holding it again; the released unit's attempt binds go and a live head keeps its own.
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
        for index in 0..self.items.len() {
            let Some(item) = self.queued_digest(index) else {
                continue;
            };
            let suffix = format!(":{item}");
            while let Some(at) = free.iter().position(|r| r.ends_with(&suffix)) {
                let receipt = free.remove(at);
                let context = (contexts.iter())
                    .find(|(r, _)| *r == receipt)
                    .map(|(_, c)| c.clone());
                let at = BindAt::Queued { item: item.clone() };
                self.items[index].entry.binds.push(AdmissionBind {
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
                    poise::serenity_prelude::MessageId::new(s.message_id),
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

/// Whether two stored originals are the same admission, ignoring only recomputed fields.
pub(super) fn same_original(a: &PendingQueueItem, b: &PendingQueueItem) -> bool {
    canonical(a) == canonical(b)
}

/// Every member bind of the delivered attempt becomes a settled one at once, keeping its nonce
/// and bound source.
pub(super) fn settle_binds(snapshot: &mut SnapshotV2, key: &AttemptRef, now: u64) {
    let retained = snapshot.retained_inputs.iter().map(|r| &r.input);
    let input = (snapshot.head_injection.iter().chain(retained)).find(|input| key.matches(input));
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

/// Settled binds leave with the terminal identities, after the same window.
pub(super) fn expire_binds(snapshot: &mut SnapshotV2, now: u64) {
    snapshot.admission_binds.retain(|b| match b.at {
        BindAt::Settled { settled_at_ms, .. } => now.saturating_sub(settled_at_ms) < 86_400_000,
        _ => true,
    });
}

impl Owner {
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
        if super::effort_continue::queue_full(next.items.len(), continuation) {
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

    /// Admits `original` under the caller's ticket; repeat it with the same ticket after Pending
    /// or a restart. An invalid ticket refuses before the owner is asked.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn v2_admit_ticket(
        &self,
        original: PendingQueueItem,
        ticket: String,
    ) -> Result<Admitted, AdmitError> {
        let ticket = Ticket::new(&ticket).map_err(AdmitError::NotCommitted)?;
        // A generation of 0 is replaced by the process's own, so it names another input after a
        // restart; the caller settles it before asking.
        if original.queued_generation == 0 {
            return Err(AdmitError::NotCommitted(
                "the original's queued generation is unsettled".into(),
            ));
        }
        self.v2_admit(Arc::new(Mutex::new(Custody::resume(&original, ticket))))
            .await
    }

    /// The third result identifies a newly admitted sole head in the same actor turn.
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
                    let ids: Vec<_> = sources.iter().map(|source| poise::serenity_prelude::MessageId::new(source.message_id)).collect();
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
                Err(AdmitError::SourceAlreadyKnown) if !active.is_empty() => Err(AdmitError::ClaimedSinceObservation),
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

    /// Reads the ticket's standing; it never recovers, commits or admits.
    pub async fn v2_admission_status(&self, ticket: String) -> Result<TicketStatus, String> {
        let ticket = Ticket::new(&ticket)?;
        self.v2_request(move |slot| {
            let owner = slot.as_ref().ok_or("V2 not adopted")?;
            Ok(owner.admission_status(&ticket))
        })
        .await
    }

    /// Test fixture: reserves the queue head under `nonce` and arms it, as a pump does before its
    /// effect; an already reserved head is only armed.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn v2_arm_head_for_tests(&self, nonce: &str) -> Result<(), String> {
        self.v2_reserve_head_for_tests(nonce, true).await
    }

    /// Test fixture: reserves the queue head under `nonce`, arming it when `arm` is set.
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

    /// Where the ticket's committed original stands; a ticket naming another original is an error.
    pub async fn v2_exact_turn(
        &self,
        original: PendingQueueItem,
        ticket: String,
    ) -> Result<TurnBind, String> {
        let ticket = Ticket::new(&ticket)?;
        self.v2_request(move |slot| {
            let owner = slot.as_ref().ok_or("V2 not adopted")?;
            owner.exact_turn(&ticket, &original)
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
        let receipt = ticket.receipt_for(&canonical(original));
        let expected = super::super::v2_types::AdmissionContext {
            original: Some(canonical(original)),
            execution: Some(execution),
        };
        // Refuse conflicting committed or unconfirmed originals before any recovery writes.
        let prefix = ticket.prefix();
        for snapshot in
            std::iter::once(&self.snapshot).chain(self.pending.iter().map(|(_, next)| next))
        {
            if snapshot.ticket_receipt(&prefix).is_some()
                && (!snapshot.knows_receipt(&receipt)
                    || Self::context_in(snapshot, &receipt) != Some(&expected))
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
        let seed = ChannelMailboxHandle::restart_seed_input(expected.execution.as_ref());
        if seed && let Some(joined) = self.join_seed(&ticket)? {
            return Ok(joined);
        }
        let (next, outcome) = self.fresh_candidate(original, continuation || seed, &[])?;
        let Some(mut next) = next else {
            return Err(AdmitError::SourceAlreadyKnown);
        };
        next.bind_admitted(&receipt, outcome, &digest(&canonical(original)));
        let bind = next
            .items
            .iter_mut()
            .flat_map(|i| &mut i.entry.binds)
            .chain(&mut next.admission_binds)
            .find(|b| b.receipt == receipt)
            .ok_or_else(|| AdmitError::NotCommitted("admission bind absent".into()))?;
        bind.context = Some(expected);
        if continuation {
            super::effort_continue::prepend(&mut next);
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

impl super::super::super::ChannelMailboxHandle {
    pub async fn v2_admit_ticket_with_context(
        &self,
        original: PendingQueueItem,
        ticket: String,
        context: serde_json::Value,
    ) -> Result<Admitted, AdmitError> {
        let ticket = Ticket::new(&ticket).map_err(AdmitError::NotCommitted)?;
        if original.queued_generation == 0 {
            return Err(AdmitError::NotCommitted(
                "the original's queued generation is unsettled".into(),
            ));
        }
        self.v2_request(move |slot| {
            Ok(match slot.as_mut() {
                Some(owner) => owner.admit_with_context(&original, ticket, context),
                None => Err(AdmitError::NotCommitted("V2 not adopted".into())),
            })
        })
        .await
        .map_err(|_| AdmitError::Pending)?
    }

    pub async fn v2_admission_context(
        &self,
        original: PendingQueueItem,
        ticket: String,
    ) -> Result<Option<serde_json::Value>, String> {
        let ticket = Ticket::new(&ticket)?;
        self.v2_request(move |slot| {
            let owner = slot.as_ref().ok_or("V2 not adopted")?;
            owner.exact_turn(&ticket, &original)?;
            let receipt = ticket.receipt_for(&canonical(&original));
            Ok(Owner::context_in(&owner.snapshot, &receipt).and_then(|c| c.execution.clone()))
        })
        .await
    }
}

#[cfg(test)]
mod context_tests;
pub(crate) mod restart_seed;

// Admission fixtures require an owner backed by confirmed parent directory fsync.
#[cfg(all(test, unix))]
pub(crate) mod tests;
