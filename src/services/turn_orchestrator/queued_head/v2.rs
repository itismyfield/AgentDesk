//! The V2 input owner the mailbox actor holds for a channel's queue file.
use super::v2_types::*;
use super::{HeadPhase, PendingQueueItem, QueueIdentity};
#[cfg(any(test, feature = "test-support"))]
use sha2::Digest;
use std::path::PathBuf;

pub mod actor;
mod attempt;
pub(crate) mod claude_handoff;
pub(crate) mod clear;
#[cfg(unix)]
mod cold_source;
mod commit;
pub(crate) mod control;
pub(crate) mod decision;
mod effort_continue;
pub mod hold_notice;
mod migration;
pub mod origin;
pub mod projection;
mod readiness_hold;
mod refused;
mod retained;
mod unkeyed;
#[cfg(unix)]
pub use retained::permanent_no_key;
pub(crate) mod retry_wait;
pub mod rotation;
pub(crate) mod routine_settlement;
pub mod source_admission;
pub mod sources;
pub(crate) mod start_failure;
pub(crate) use super::v2_types::AttemptRef;
pub use attempt::WriterLease;
pub use commit::Fault;
#[cfg(any(test, feature = "test-support"))]
use source_admission::AdmitError;
pub(crate) use source_admission::Ticket;

#[derive(PartialEq, Eq)]
pub(crate) struct NativeReservation {
    stamp: uuid::Uuid,
    pub frame: String,
    pub followers: Vec<QueueIdentity>,
    pub episode: Option<crate::domain::human_input::native_source::Episode>,
}

pub struct Owner {
    pub snapshot: SnapshotV2,
    pub path: PathBuf,
    pub bytes: Option<String>,
    pub(crate) pending: Option<(String, SnapshotV2)>,
    pub fault: Fault,
    native_reservation: Option<uuid::Uuid>,
    /// Ticket admissions committed while their caller saw Pending, with the outcome owed to it.
    unacknowledged: Vec<(String, source_admission::Admitted)>,
    /// The front the drive handed to a turn by exact ticket and original; one owner claim spends it.
    front_grant: Option<Front>,
    /// The front a turn claimed from its grant; one reserve takes it.
    front_claim: Option<Front>,
    /// A claim's unit stays fixed while arrivals extend the queue behind it.
    claimed_followers: Vec<PendingQueueItem>,
    /// The current claim's process-unique number: another owner's or an earlier claim never reserves.
    claim_number: u64,
    /// The current grant's process-unique number: an earlier grant of the same front never waits.
    #[cfg(unix)]
    grant_number: u64,
    /// The front a refusal before any key returned to wait for a real wake; never persisted.
    held: Option<u64>,
    /// The attempt whose first key its original's readiness due refused; never persisted.
    due_refused: Option<AttemptRef>,
    /// The attempt whose first key the owner approved before that due; never persisted.
    first_key_approved: Option<AttemptRef>,
    /// The uncapped original a grant started timing and that start; never persisted.
    granted: Option<(RefusedMember, u64)>,
    modal_notice: Option<(RefusedMember, std::sync::Weak<hold_notice::ModalWait>)>,
    /// Hold episodes already at their cap at boot and still awaiting a readiness judgement.
    unread_boot_holds: Option<Vec<(RefusedMember, u64)>>,
    /// Diagnostic identity and successful commit count for this adoption; neither authorizes writes.
    incarnation: uuid::Uuid,
    last_success_sequence: u64,
    starts: start_failure::Starts,
    /// Warm for a first adoption, or once a restart's adoption settles a delivered input; until
    /// then its hold notice waits out the cold grace. Never persisted.
    warm: bool,
    /// Whether the open commit candidate settles a delivered input: its landing, here or in a
    /// later recovery, warms the session.
    warming: bool,
    #[cfg(unix)]
    drive_changes: tokio::sync::watch::Sender<()>,
}

#[derive(Clone, Copy, Debug)]
pub enum DriveBlock {
    HeadInjection,
    StartClosing,
    EffortRestart,
    #[cfg(unix)]
    OutstandingClaim,
    #[cfg(unix)]
    RetryWait,
}

#[cfg(unix)]
pub struct DriveState {
    pub source: (u64, u64),
    pub blocked: Option<DriveBlock>,
    pub due: Option<u64>,
    pub changes: tokio::sync::watch::Receiver<()>,
}

/// The owner's unattempted front as the drive hands it on: its slot's ticket and the original.
pub(crate) type Front = (Option<String>, PendingQueueItem);

fn is_front(a: &Front, b: &Front) -> bool {
    a.0 == b.0 && same(&a.1, &b.1)
}

use crate::services::turn_orchestrator::ChannelMailboxHandle;

impl ChannelMailboxHandle {
    /// An absent context is Discord; a stored headless iMessage or Decision input is also a person's.
    pub fn person_input(context: Option<&serde_json::Value>) -> bool {
        context.is_none_or(|context| {
            context["origin"] == "imessage"
                || (context["origin"] == "headless"
                    && (context["source"] == "imessage" || Self::decision_input(context))
                    && context["metadata"].get("routine_id").is_none())
        })
    }

    /// A headless context under the Decision source whose origin names an event. Every request
    /// entry refuses that source, so only the Decision delivery of an approved event stores one.
    pub fn decision_input(context: &serde_json::Value) -> bool {
        context["origin"] == "headless"
            && context["source"] == crate::db::decisions::SOURCE
            && context
                .pointer("/metadata/human_input/origin_id")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|origin| crate::db::decisions::event_of_origin(origin).is_some())
    }
}

impl Owner {
    /// Reuses the stored canonical original, including its generation, without accepting changed input.
    pub fn retry_original(
        &self,
        raw: &str,
        candidate: &PendingQueueItem,
    ) -> Result<PendingQueueItem, String> {
        let ticket = Ticket::new(raw)?;
        let prefix = format!("tk:{raw}:");
        let snapshots = std::iter::once(&self.snapshot).chain(self.pending.iter().map(|(_, s)| s));
        let saved = snapshots.flat_map(|s| &s.admission_binds).find_map(|b| {
            b.receipt
                .starts_with(&prefix)
                .then_some(b.context.as_ref()?.original.as_ref()?)
        });
        let stored = self
            .ticket_original(&ticket)
            .map(Ok)
            .or_else(|| {
                saved.map(|v| {
                    serde_json::from_value::<PendingQueueItem>(v.clone()).map_err(|e| e.to_string())
                })
            })
            .transpose()?;
        let Some(stored) = stored else {
            return Ok(candidate.clone());
        };
        let mut compared = candidate.clone();
        compared.queued_generation = stored.queued_generation;
        if !source_admission::same_original(&stored, &compared) {
            return Err("ticket input differs".into());
        }
        Ok(stored)
    }

    fn person_at(&self, index: usize) -> bool {
        let Some(digest) = self.snapshot.queued_digest(index) else {
            return false;
        };
        let mut contexts = self
            .snapshot
            .admission_binds
            .iter()
            .filter_map(|bind| match &bind.at {
                BindAt::Queued { index: at, item } if *at == index && *item == digest => {
                    Some(bind.context.as_ref().and_then(|c| c.execution.as_ref()))
                }
                _ => None,
            });
        contexts.all(ChannelMailboxHandle::person_input)
    }

    /// Moves the earliest person ahead of waiting machine starts, with every queued bind in one commit.
    pub fn prefer_person(&mut self, held: &Front) -> Result<bool, String> {
        if self.effort_blocks(None)
            || !self.front().is_some_and(|front| is_front(&front, held))
            || self.person_at(0)
            || self.seed_front()
        {
            return Ok(false);
        }
        let Some(index) = (1..self.snapshot.items.len()).find(|index| self.person_at(*index))
        else {
            return Ok(false);
        };
        let mut next = self.snapshot.clone();
        next.items[..=index].rotate_right(1);
        for bind in &mut next.admission_binds {
            if let BindAt::Queued { index: at, .. } = &mut bind.at {
                if *at == index {
                    *at = 0;
                } else if *at < index {
                    *at += 1;
                }
            }
        }
        self.commit(next)?;
        self.revoke_front();
        self.held = None;
        Ok(true)
    }

    pub fn adopt(path: PathBuf, namespace: String) -> Result<Self, String> {
        let bytes = match std::fs::read_to_string(&path) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.to_string()),
        };
        // Only state an earlier incarnation committed makes this adoption a restart.
        let warm = bytes.is_none();
        let snapshot = match bytes.as_deref() {
            Some(raw) => sources::restore(raw, &namespace)?,
            None => SnapshotV2 {
                version: 2,
                admission_receipts: vec![],
                unbound_admission_members: Default::default(),
                admission_sequence: 0,
                admission_binds: Vec::new(),
                routine_withdrawals: Default::default(),
                items: vec![],
                head_injection: None,
                retained_inputs: vec![],
                refused_inputs: vec![],
                readiness_holds: vec![],
                unkeyed_attempts: vec![],
                hold_notices: vec![],
                refused_fronts: vec![],
                terminal_identities: vec![],
                source_bindings: Vec::new(),
                namespace: Some(namespace),
                owed_drop_receipts: Vec::new(),
                unfinished_handoff: None,
                effort_restart: None,
                retry: Default::default(),
                rotation: None,
            },
        };
        let mut owner = Self {
            snapshot,
            path,
            bytes,
            pending: None,
            fault: Fault::None,
            native_reservation: None,
            unacknowledged: Vec::new(),
            front_grant: None,
            front_claim: None,
            claimed_followers: Vec::new(),
            held: None,
            due_refused: None,
            first_key_approved: None,
            granted: None,
            modal_notice: None,
            unread_boot_holds: None,
            claim_number: 0,
            #[cfg(unix)]
            grant_number: 0,
            incarnation: uuid::Uuid::new_v4(),
            last_success_sequence: 0,
            starts: start_failure::Starts::default(),
            warm,
            warming: false,
            #[cfg(unix)]
            drive_changes: tokio::sync::watch::channel(()).0,
        };
        // A restored bootstrap is possibly sent; missing deadline never proves NotSent.
        let mut restored = owner.snapshot.clone();
        owner.restore_effort_receipt(&mut restored)?;
        if owner.bytes.is_some()
            && let Some(head) = restored.head_injection.as_mut()
            && head.phase != HeadPhase::Reserved
            && matches!(head.payload_window, Some(PayloadWindow::Bootstrap))
        {
            head.phase = if head.routine_delivery == Some(RoutineDelivery::AwaitingKey) {
                HeadPhase::Reserved
            } else {
                HeadPhase::Unknown
            };
        }
        owner.commit(restored)?;
        owner.project_slots();
        Ok(owner)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn enqueue(&mut self, item: &PendingQueueItem) -> Result<bool, AdmitError> {
        if self.pending.is_some() {
            return Err(AdmitError::NotCommitted("owner recovery required".into()));
        }
        if self.fenced(item) {
            return Ok(false);
        }
        if self.snapshot.items.len() >= 30 {
            return Err(AdmitError::Full);
        }
        let mut next = self.snapshot.clone();
        next.prune_binds();
        next.items.push(item.clone());
        self.admit_commit(next, None)?;
        Ok(true)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn enqueue_fixture(&mut self, item: &PendingQueueItem) -> Result<bool, AdmitError> {
        self.enqueue(item)
    }

    pub(crate) fn native_reservation(
        &mut self,
        key: &AttemptRef,
        original: &PendingQueueItem,
        namespace: &str,
    ) -> Result<NativeReservation, String> {
        let head = self
            .snapshot
            .head_injection
            .as_ref()
            .ok_or("missing reservation")?;
        if self.pending.is_some()
            || head.phase != HeadPhase::Reserved
            || !key.matches(head)
            || key.attempt.nonce.is_empty()
            || key.identity != sources::identity(original)
            || self.snapshot.namespace.as_deref() != Some(namespace)
            || namespace.split('/').next() != Some(key.attempt.provider.as_str())
            || !same(&head.original, original)
            || head
                .members()
                .any(|member| member.channel_id != original.channel_id)
            || !front_holds(&self.snapshot.items, head)
        {
            return Err("stale native reservation".into());
        }
        let payload = head.payload.as_ref().ok_or("unprepared reservation")?;
        let episode = payload
            .attribution
            .get("native_intent")
            .map(|_| self.native_intent())
            .transpose()?
            .flatten();
        let stamp = self
            .native_reservation
            .get_or_insert_with(uuid::Uuid::new_v4);
        Ok(NativeReservation {
            stamp: *stamp,
            frame: payload.frame.clone(),
            followers: head.members().skip(1).map(sources::identity).collect(),
            episode,
        })
    }

    pub fn reserve(
        &mut self,
        attempt: AttemptIdentity,
        payload: PreparedPayload,
    ) -> Result<AttemptRef, String> {
        self.reserve_typed(attempt, payload).map_err(String::from)
    }

    pub fn reserve_typed(
        &mut self,
        attempt: AttemptIdentity,
        payload: PreparedPayload,
    ) -> Result<AttemptRef, BeforeEffect> {
        if self.snapshot.head_injection.is_some() {
            return Err("active head".into());
        }
        if self.effort_blocks(self.snapshot.items.first()) {
            return Err(BeforeEffect::EffortContinuationBarrier);
        }
        self.place(self.snapshot.clone(), attempt, payload)
    }

    /// Fixes the unit `payload` names over the queue front of `next`, binds every member's ticket
    /// to the one attempt and commits it all at once.
    fn place(
        &mut self,
        mut next: SnapshotV2,
        attempt: AttemptIdentity,
        payload: PreparedPayload,
    ) -> Result<AttemptRef, BeforeEffect> {
        if let Some(journal) = &next.unfinished_handoff {
            if attempt.target.host != "herdr"
                || attempt.target.owner != journal.logical
                || !journal.ended
            {
                return Err(BeforeEffect::HandoffNotReady);
            }
            next.unfinished_handoff = None;
        }
        let original = next.items.first().ok_or("empty queue")?.clone();
        if let Some(hold) = next.readiness_hold(&original) {
            if let Some(cold) = &hold.cold_pane
                && (cold.attempt.provider != attempt.provider
                    || cold.attempt.target != attempt.target
                    || cold.attempt.source != attempt.source)
            {
                return Err("cold pane execution changed".into());
            }
            if hold.matching_followers(payload.followers.iter()).count() != payload.followers.len()
            {
                return Err("retry includes members outside its readiness hold".into());
            }
        }
        self.time_first_attempt(&mut next, &original, &payload.followers);
        let identity = sources::identity(&original);
        let key = AttemptRef {
            identity: identity.clone(),
            attempt: attempt.clone(),
        };
        let head = InputAttempt {
            identity,
            original,
            phase: HeadPhase::Reserved,
            attempt: Some(attempt),
            payload: Some(payload),
            confirmation_deadline_ms: None,
            resolved_source: None,
            payload_window: None,
            routine_delivery: None,
            resolved_target: None,
            preparation_hold: None,
            legacy_attempt: None,
        };
        if !front_holds(&next.items, &head) {
            return Err("unit members differ from the queue front".into());
        }
        let reset: Vec<_> = head.members().cloned().collect();
        next.head_injection = Some(head);
        next.bind_reserved();
        // A reserve that did not commit leaves the drive's right in place, so the drive stops.
        self.commit(next)?;
        self.native_reservation = None;
        self.finish_boot_read(&reset[0]);
        self.reset_start_failures(&reset);
        self.revoke_front();
        Ok(key)
    }

    /// Reserves the prepared queue front as one unit: `prepared` gives each original's shown name
    /// and single-input body; the first original it does not know starts the next unit.
    #[cfg(any(test, feature = "test-support"))]
    pub fn reserve_unit(
        &mut self,
        attempt: AttemptIdentity,
        prepared: impl Fn(&PendingQueueItem) -> Option<(String, String)>,
    ) -> Result<AttemptRef, String> {
        let payload = self.unit(&prepared)?;
        self.reserve(attempt, payload)
    }

    /// Rebuilds a reserved unit whose write permit is not handed over yet over the current front,
    /// keeping originals, tickets and order; the old key can no longer arm, so it never writes.
    #[cfg(any(test, feature = "test-support"))]
    pub fn reprepare(
        &mut self,
        key: &AttemptRef,
        nonce: String,
        prepared: impl Fn(&PendingQueueItem) -> Option<(String, String)>,
    ) -> Result<AttemptRef, String> {
        let head = self
            .snapshot
            .head_injection
            .as_ref()
            .ok_or("no reserved unit")?;
        if !key.matches(head) || head.phase != HeadPhase::Reserved {
            return Err("the write permit was already handed over".into());
        }
        if nonce.is_empty() || nonce == key.attempt.nonce {
            return Err("a reprepared unit needs a distinct nonce".into());
        }
        let payload = self.unit(&prepared)?;
        let mut attempt = key.attempt.clone();
        attempt.nonce = nonce;
        let mut next = self.snapshot.clone();
        next.head_injection = None;
        self.place(next, attempt, payload).map_err(String::from)
    }

    /// The one ordered member list a unit is made of, and the frame and digest rendered from it.
    #[cfg(any(test, feature = "test-support"))]
    fn unit(
        &self,
        prepared: &impl Fn(&PendingQueueItem) -> Option<(String, String)>,
    ) -> Result<PreparedPayload, String> {
        let views: Vec<MemberView> = (self.snapshot.items.iter())
            .map_while(|item| {
                let (name, body) = prepared(item)?;
                Some(MemberView {
                    original: item.clone(),
                    name,
                    body,
                })
            })
            .collect();
        if views.is_empty() {
            return Err("no prepared queue head".into());
        }
        let frame = render(&views);
        let digest = sha2::Sha256::digest(frame.as_bytes());
        let members: Vec<u64> = views.iter().map(|view| view.original.message_id).collect();
        Ok(PreparedPayload {
            digest: hex::encode(digest),
            frame,
            attribution: serde_json::json!({ "members": members }),
            followers: views
                .into_iter()
                .skip(1)
                .map(|view| view.original)
                .collect(),
        })
    }

    /// The unattempted queue front, named by the ticket bound to its slot; a migrated or partly
    /// admitted front has none and still runs, without settling any ticket.
    pub fn front(&self) -> Option<Front> {
        let original = self.snapshot.items.first()?;
        self.front_block(original)
            .is_none()
            .then(|| (self.snapshot.front_ticket(), original.clone()))
    }

    fn front_block(&self, original: &PendingQueueItem) -> Option<DriveBlock> {
        if self.snapshot.head_injection.is_some() {
            Some(DriveBlock::HeadInjection)
        } else if self.starts.closing.is_some() {
            Some(DriveBlock::StartClosing)
        } else if self.effort_blocks(Some(original)) {
            Some(DriveBlock::EffortRestart)
        } else {
            None
        }
    }

    /// Reads the exact source, due and change signal in one mailbox turn.
    #[cfg(unix)]
    pub fn drive_state(&self, notices: bool) -> Option<DriveState> {
        let original = self
            .snapshot
            .head_injection
            .as_ref()
            .map(|head| &head.original)
            .or_else(|| self.snapshot.items.first())?;
        let blocked = self.front_block(original).or_else(|| {
            if self.front_outstanding() {
                Some(DriveBlock::OutstandingClaim)
            } else {
                self.front()
                    .filter(|front| self.retry_waiting_for_recheck(front))
                    .map(|_| DriveBlock::RetryWait)
            }
        });
        Some(DriveState {
            source: (original.message_id, original.queued_generation),
            blocked,
            due: self.drive_due(notices),
            changes: self.drive_changes.subscribe(),
        })
    }

    #[cfg(unix)]
    pub fn drive_due(&self, notices: bool) -> Option<u64> {
        if notices {
            self.settle_due()
        } else {
            self.deadline_due()
        }
    }

    /// The queued originals behind the front that join its one prompt, merged as the legacy queue
    /// merges consecutive input: one author, no reply boundary, one route.
    pub fn followers(&self) -> Vec<PendingQueueItem> {
        if self.front_claim.is_some() {
            return self.claimed_followers.clone();
        }
        self.current_followers()
    }

    fn current_followers(&self) -> Vec<PendingQueueItem> {
        use crate::services::turn_orchestrator::pending_queue_item_to_intervention as soft;
        let (now, instant) = (std::time::SystemTime::now(), std::time::Instant::now());
        let mut items = self.snapshot.items.iter();
        let Some(head) = items.next() else {
            return Vec::new();
        };
        // A machine owns its next turn; person inputs may merge only with other person inputs.
        if !self.person_at(0) {
            return Vec::new();
        }
        let people = (1..self.snapshot.items.len())
            .take_while(|index| self.person_at(*index))
            .count();
        let head = soft(head.clone(), now, instant);
        let merges =
            |item: &&PendingQueueItem| head.merges_with(&soft((*item).clone(), now, instant));
        let candidates = items.take(people).take_while(merges).take_while(|item| {
            self.retry_member(self.snapshot.items.first().expect("front"), item)
        });
        match self.front_hold() {
            Some(hold) => hold.matching_followers(candidates).cloned().collect(),
            None => candidates.cloned().collect(),
        }
    }

    /// Lets one owner claim presenting exactly this front start a turn; `false` grants nothing
    /// while the front sits in an armed retry wait.
    pub fn grant_front(&mut self, front: &Front) -> Result<bool, String> {
        self.held = None;
        match self.front() {
            Some(now) if is_front(&now, front) && self.retry_waiting(&now) => Ok(false),
            Some(now) if is_front(&now, front) => {
                #[cfg(unix)]
                {
                    use std::sync::atomic::{AtomicU64, Ordering};
                    static GRANTS: AtomicU64 = AtomicU64::new(1);
                    self.grant_number = GRANTS.fetch_add(1, Ordering::Relaxed);
                }
                self.front_grant = Some(now);
                Ok(true)
            }
            _ => Err("not the owner's unattempted front".into()),
        }
    }

    /// The number of the grant `front` holds while no claim spent it.
    #[cfg(unix)]
    pub fn grant_number_of(&self, front: &Front) -> Option<u64> {
        let granted = (self.front_grant.as_ref()).is_some_and(|g| is_front(g, front));
        (granted && self.front_claim.is_none()).then_some(self.grant_number)
    }

    /// The owner's turn claim spends the grant only when it and the current front are exactly
    /// `front`; a refused claim leaves it for the front it was granted to.
    pub fn claim_turn(&mut self, message: u64, front: &Front) -> Option<Front> {
        let granted = front.1.message_id == message
            && self
                .front_grant
                .as_ref()
                .is_some_and(|g| is_front(g, front))
            && self.front().is_some_and(|now| is_front(&now, front));
        if !granted {
            return None;
        }
        static CLAIMS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        self.claim_number = CLAIMS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.claimed_followers = self.current_followers();
        self.front_claim = self.front_grant.take();
        self.front_claim.clone()
    }

    pub fn claim_number(&self) -> u64 {
        self.claim_number
    }

    /// Whether this exact front, claimed by the owner's turn, is still the front `message` names.
    pub fn claimed(&self, message: u64, front: &Front) -> bool {
        front.1.message_id == message
            && self
                .front_claim
                .as_ref()
                .is_some_and(|c| is_front(c, front))
            && self.front().is_some_and(|now| is_front(&now, front))
    }

    /// Reserves the front a turn claimed, once, without spending a grant again; a front the queue
    /// moved since the claim reserves nothing.
    pub fn reserve_claimed(
        &mut self,
        (front, number): (&Front, u64),
        attempt: AttemptIdentity,
        payload: PreparedPayload,
    ) -> Result<AttemptRef, BeforeEffect> {
        let claimed = number == self.claim_number
            && (self.front_claim.as_ref()).is_some_and(|c| is_front(c, front))
            && self.front().is_some_and(|now| is_front(&now, front));
        let same_members = payload.followers.len() == self.claimed_followers.len()
            && payload
                .followers
                .iter()
                .zip(&self.claimed_followers)
                .all(|(a, b)| same(a, b));
        if !claimed || !same_members {
            return Err(BeforeEffect::FrontChanged);
        }
        self.reserve_typed(attempt, payload)
    }

    /// Whether the drive's right on the front is still neither spent by a reserve nor revoked.
    /// Whether the last handoff of `message` was held to wait for a real wake; read once.
    pub fn take_held(&mut self, message: u64) -> bool {
        self.held.take() == Some(message)
    }

    /// Holds the granted front unclaimed, as a refusal before any key does, so a read of its cause
    /// wakes the drive; any pre-key grant or claim is withdrawn.
    pub fn hold_front(&mut self, front: &Front) -> Result<(), String> {
        if !self.front().is_some_and(|now| is_front(&now, front)) {
            return Err("not the owner's unattempted front".into());
        }
        self.revoke_front();
        self.held = Some(front.1.message_id);
        Ok(())
    }

    /// Records the event wait of an unused grant while leaving an in-flight claim alone.
    #[cfg(unix)]
    pub fn hold_unclaimed_front(&mut self, front: &Front, grant: u64) -> Result<(), String> {
        if self.grant_number_of(front) == Some(grant) {
            self.keep_pre_reserve_episode(front)?;
            self.hold_front(front)?;
        }
        Ok(())
    }

    pub fn front_outstanding(&self) -> bool {
        self.front_grant.is_some() || self.front_claim.is_some()
    }

    #[cfg(all(unix, any(test, feature = "test-support")))]
    pub fn last_grant_number_for_test(&self) -> u64 {
        self.grant_number
    }

    #[cfg(unix)]
    pub fn readiness_refused(&self, message: u64, generation: Option<u64>) -> bool {
        self.snapshot.refused_fronts.iter().any(|refused| {
            let id = &refused.input.identity;
            id.primary == message && generation.is_none_or(|queued| queued == id.queued_generation)
        })
    }

    /// Withdraws that right; only taking or replacing the queue front itself does.
    fn revoke_front(&mut self) {
        (self.front_grant, self.front_claim) = (None, None);
        self.claimed_followers.clear();
    }

    /// Whether any source the owner holds, queued, attempted, retained, refused or settled, is
    /// `message`.
    fn holds(&self, message: u64) -> bool {
        let s = &self.snapshot;
        let attempts = s
            .head_injection
            .iter()
            .chain(s.retained_inputs.iter().map(|r| &r.input));
        let mut held = s
            .items
            .iter()
            .chain(attempts.flat_map(InputAttempt::members));
        let names = |item: &PendingQueueItem| {
            item.message_id == message || item.source_message_ids.contains(&message)
        };
        let settled = (s.terminal_identities.iter()).any(|t| {
            t.identity.primary == message
                || t.identity.sources.iter().any(|x| x.message_id == message)
        });
        let refused = (s.refused_inputs.iter()).any(|r| r.names(message))
            || (s.refused_fronts.iter()).any(|r| r.names(message));
        held.any(names) || settled || refused
    }

    /// Whether this owner refuses a legacy turn claim for `message`: a source it holds never
    /// starts, and another claim keeps V1's order; its own front starts only through `claim_turn`.
    pub(crate) fn blocks_claim(
        &self,
        message: u64,
        order: crate::services::turn_orchestrator::TurnAdmissionOrder,
    ) -> bool {
        use crate::services::turn_orchestrator::TurnAdmissionOrder;
        self.effort_blocks(None)
            || self.holds(message)
            || self.snapshot.head_injection.is_some()
            || (order != TurnAdmissionOrder::Immediate && !self.snapshot.items.is_empty())
    }

    pub fn json(&self) -> Result<serde_json::Value, String> {
        serde_json::to_value(&self.snapshot).map_err(|error| error.to_string())
    }
}

#[cfg(unix)]
impl SnapshotV2 {
    pub(crate) fn native_members(
        &self,
        key: &AttemptRef,
        channel: u64,
        namespace: &str,
        frame_hash: &str,
    ) -> Option<(HeadPhase, Vec<QueueIdentity>)> {
        use sha2::{Digest, Sha256};
        let active = self
            .head_injection
            .as_ref()
            .filter(|head| key.matches(head));
        let retained = self
            .retained_inputs
            .iter()
            .map(|r| &r.input)
            .filter(|input| key.matches(input));
        let mut matches = active.into_iter().chain(retained);
        let input = matches.next()?;
        let payload = input.payload.as_ref()?;
        if self.version != 2
            || self.namespace.as_deref() != Some(namespace)
            || matches.next().is_some()
            || sources::identity(&input.original) != key.identity
            || input.members().any(|m| m.channel_id != Some(channel))
            || active.is_some() && !front_holds(&self.items, input)
            || payload.digest != frame_hash
            || hex::encode(Sha256::digest(payload.frame.as_bytes())) != frame_hash
        {
            return None;
        }
        Some((
            input.phase,
            input.members().skip(1).map(sources::identity).collect(),
        ))
    }
}

impl InputAttempt {
    /// Every original this attempt carries, the head original first, in arrival order.
    pub fn members(&self) -> impl Iterator<Item = &PendingQueueItem> {
        let followers = self
            .payload
            .iter()
            .flat_map(|payload| payload.followers.iter());
        std::iter::once(&self.original).chain(followers)
    }
}

/// One queued original as the caller prepared it for a unit: its shown name and prompt body.
#[cfg(any(test, feature = "test-support"))]
struct MemberView {
    original: PendingQueueItem,
    name: String,
    body: String,
}

/// The unit's body without the busy header the leaf adds for the first author: each original's
/// body in arrival order, with an author line only where the author changes after the first.
#[cfg(any(test, feature = "test-support"))]
fn render(views: &[MemberView]) -> String {
    let mut author = None;
    let bodies = views.iter().map(|view| {
        let item = &view.original;
        let who = (item.author_id, item.author_is_bot);
        if author.replace(who).is_none_or(|before| before == who) {
            return view.body.clone();
        }
        let id = item.author_id.to_string();
        let line = crate::services::tui_input::human_frame::idle(&view.name, &id, "");
        format!("{line}\n{}", view.body)
    });
    bodies.collect::<Vec<_>>().join("\n\n")
}

/// Exact stored input equality, excluding mutable queue notice bookkeeping.
pub(super) fn same(a: &PendingQueueItem, b: &PendingQueueItem) -> bool {
    let (mut a, mut b) = (a.clone(), b.clone());
    a.queue_notice_claimed = None;
    b.queue_notice_claimed = None;
    serde_json::to_value(a)
        .ok()
        .is_some_and(|a| serde_json::to_value(b).ok() == Some(a))
}

/// Whether the queue front holds exactly `input`'s members, in order; every consumer that
/// removes, keeps or restores a unit asks this one question.
pub(super) fn front_holds(items: &[PendingQueueItem], input: &InputAttempt) -> bool {
    let members: Vec<_> = input.members().collect();
    let front = items.get(..members.len());
    front.is_some_and(|front| front.iter().zip(&members).all(|(a, b)| same(a, b)))
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub(super) mod retry_wait_test_support;
// Unit fixtures adopt real owner files, which need a confirmed parent directory fsync.
#[cfg(all(test, unix))]
#[path = "v2/retry_wait_tests.rs"]
pub(crate) mod retry_wait_tests;
#[cfg(all(test, unix))]
#[path = "v2/unit_tests.rs"]
mod unit_tests;

#[derive(Debug)]
pub enum BeforeEffect {
    EffortContinuationBarrier,
    HandoffNotReady,
    FrontChanged,
    WriterBusy,
    Other(String),
}

impl From<String> for BeforeEffect {
    fn from(detail: String) -> Self {
        Self::Other(detail)
    }
}

impl From<&str> for BeforeEffect {
    fn from(detail: &str) -> Self {
        Self::Other(detail.into())
    }
}

impl From<BeforeEffect> for String {
    fn from(refusal: BeforeEffect) -> Self {
        match refusal {
            BeforeEffect::EffortContinuationBarrier => {
                "NotSent(\"effort_continuation_barrier\")".into()
            }
            BeforeEffect::HandoffNotReady => "NotSent(\"handoff_not_ready\")".into(),
            BeforeEffect::FrontChanged => "NotSent(\"front_not_granted\")".into(),
            BeforeEffect::WriterBusy => "physical writer busy".into(),
            BeforeEffect::Other(detail) => detail,
        }
    }
}
