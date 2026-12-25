//! A restart's greeting waits behind the unit already in flight and ahead of every other input.
use super::*;
use crate::db::turns::TerminalOutcome;

pub const SOURCE: &str = "agentdesk_restart_seed";

/// Where a restart's greeting stands, read from its ticket's receipt and binds alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeedStatus {
    /// The owner has no receipt or other evidence for this ticket, which can also happen after an
    /// older committed greeting loses its cache entry and bind.
    Absent,
    Queued,
    Attempt,
    Settled,
    /// Its start failed or its delivery is uncertain; the owner's notice says so.
    Retained,
    /// Committed once and no longer held: withdrawn, cleared or expired. Not evidence of a clear.
    Gone,
}

impl ChannelMailboxHandle {
    pub fn restart_seed_input(context: Option<&serde_json::Value>) -> bool {
        context
            .is_some_and(|context| context["origin"] == "headless" && context["source"] == SOURCE)
    }
}

impl SnapshotV2 {
    fn seed_bind(&self, index: usize) -> Option<&AdmissionBind> {
        self.queued_binds(index).find(|bind| {
            ChannelMailboxHandle::restart_seed_input(
                bind.context.as_ref().and_then(|c| c.execution.as_ref()),
            )
        })
    }

    /// The queued greeting, if one waits: at most one is ever queued.
    pub(in super::super) fn queued_seed(&self) -> Option<usize> {
        (0..self.items.len()).find(|index| self.seed_bind(*index).is_some())
    }
}

fn waits_as_verified_human(item: &PendingQueueItem) -> bool {
    let sources = &item.source_message_queued_generations;
    item.entry.start_failures == 0
        && item.entry.retry.is_none()
        && !sources.is_empty()
        && sources.iter().all(|source| source.verified_human)
}

impl Owner {
    pub fn restarting(&self, nonce: &str) -> bool {
        self.snapshot
            .queued_seed()
            .and_then(|i| self.snapshot.seed_bind(i))
            .and_then(|b| b.context.as_ref()?.execution.as_ref())
            .is_some_and(|c| c["metadata"]["restart_seed"]["target_nonce"] == nonce)
    }

    /// Whether the unattempted front is a restart's greeting, which nothing may overtake.
    pub(in super::super) fn seed_front(&self) -> bool {
        self.snapshot.seed_bind(0).is_some()
    }

    /// The members the owner already sends or a turn already claimed; the greeting follows them.
    pub(in super::super) fn protected_unit(&self) -> usize {
        match &self.snapshot.head_injection {
            Some(head) => head.members().count(),
            None if self.front_claim.is_some() => 1 + self.claimed_followers.len(),
            None => 0,
        }
    }

    /// A second restart uses the greeting already queued: its ticket gets a receipt and a bind on
    /// that slot in one commit, and no second greeting is admitted.
    pub(super) fn join_seed(&mut self, ticket: &Ticket) -> Result<Option<Admitted>, AdmitError> {
        if self.effort_blocks(None) {
            return Err(AdmitError::NotCommitted("effort restart pending".into()));
        }
        let Some(index) = self.snapshot.queued_seed() else {
            return Ok(None);
        };
        if self.pending.is_some() {
            return Err(AdmitError::NotCommitted("owner recovery required".into()));
        }
        let mut next = self.snapshot.clone();
        let mut alias = next.seed_bind(index).expect("queued seed bind").clone();
        let whole = alias
            .receipt
            .rsplit_once(':')
            .map_or("", |(_, digest)| digest);
        let joined = format!("{}{whole}", ticket.prefix());
        alias.receipt = joined;
        if next.knows_receipt(&alias.receipt) {
            return Ok(Some(Admitted::Duplicate));
        }
        let receipt = alias.receipt.clone();
        next.items[index].entry.binds.push(alias);
        self.admit_commit(next, Some(receipt))?;
        Ok(Some(Admitted::Duplicate))
    }

    /// Moves the greeting just pushed at the tail behind the protected unit, with every bind.
    pub(super) fn place_seed(&self, next: &mut SnapshotV2) -> usize {
        let at = self.protected_unit().min(next.items.len() - 1);
        Self::place_tail(next, at);
        at
    }

    fn tried_unit(&self) -> usize {
        let behind = self.snapshot.items.iter().skip(1);
        self.front_hold()
            .map_or(usize::from(self.front_outstanding()), |hold| {
                1 + hold.matching_followers(behind).count()
            })
    }

    pub(super) fn place_by_message(&self, next: &mut SnapshotV2, history: bool) -> bool {
        let last = next.items.len() - 1;
        let fresh = &next.items[last];
        let mut at = last;
        let tried = if history { 0 } else { self.tried_unit() };
        let protected = tried.max(self.protected_unit().max(usize::from(self.seed_front())));
        while at > protected && (history || waits_as_verified_human(fresh)) {
            let before = &next.items[at - 1];
            if before.queued_generation != fresh.queued_generation
                || before.message_id <= fresh.message_id
                || !self.person_at(at - 1)
                || !(history || waits_as_verified_human(before))
            {
                break;
            }
            at -= 1;
        }
        if at != last {
            Self::place_tail(next, at);
        }
        at != last && at == 0
    }

    fn place_tail(next: &mut SnapshotV2, at: usize) {
        next.items[at..].rotate_right(1);
    }

    /// The front right changes hands only when the greeting became the front itself.
    pub(super) fn seed_placed(&mut self, at: usize) {
        if at == 0 {
            self.revoke_front();
            self.held = None;
        }
    }

    pub(crate) fn seed_status(&self, ticket: &Ticket) -> SeedStatus {
        let prefix = ticket.prefix();
        let snapshot = &self.snapshot;
        let Some(receipt) = snapshot.ticket_receipt(&prefix) else {
            return SeedStatus::Absent;
        };
        let binds = || snapshot.binds().filter(|b| b.receipt == *receipt);
        let live = |attempt: &AttemptIdentity| {
            (snapshot.head_injection.as_ref()).is_some_and(|h| h.attempt.as_ref() == Some(attempt))
        };
        if snapshot.queued_index(receipt).is_some() {
            SeedStatus::Queued
        } else if binds().any(|b| matches!(&b.at, BindAt::Attempt { attempt, .. } if live(attempt)))
        {
            SeedStatus::Attempt
        } else if binds().any(|b| matches!(b.at, BindAt::Settled { .. })) {
            SeedStatus::Settled
        } else if binds().any(|b| matches!(b.at, BindAt::Opaque | BindAt::Attempt { .. })) {
            SeedStatus::Retained
        } else {
            SeedStatus::Gone
        }
    }

    /// Takes the still queued greeting out with a cancelled receipt; a started one stays.
    pub(crate) fn withdraw_seed(&mut self, ticket: &Ticket) -> Result<bool, String> {
        if self.pending.is_some() && self.recover().is_err() && self.pending.is_some() {
            return Err("restart greeting withdrawal commit is unconfirmed".into());
        }
        let prefix = ticket.prefix();
        let at = self
            .snapshot
            .items
            .iter()
            .position(|i| i.entry.binds.iter().any(|b| b.receipt.starts_with(&prefix)));
        let Some(at) = at.filter(|at| *at >= self.protected_unit()) else {
            return Ok(false);
        };
        let mut next = self.snapshot.clone();
        next.owe_queued([at], TerminalOutcome::Cancelled, origin::now_ms());
        next.items.remove(at);
        self.commit(next)?;
        self.seed_placed(at);
        Ok(true)
    }

    /// Whether the current claim `number` still holds `front`, an unreserved greeting.
    fn seed_claimed(&self, front: &Front, number: u64) -> bool {
        number == self.claim_number
            && self.claimed(front.1.message_id, front)
            && self.snapshot.head_injection.is_none()
            && self.seed_front()
    }

    /// Whether `key` is the live attempt of a restart greeting.
    pub fn seed_attempt(&self, key: &AttemptRef) -> bool {
        let head = self.snapshot.head_injection.as_ref();
        head.is_some_and(|head| key.matches(head))
            && self.snapshot.admission_binds.iter().any(|b| {
                of_attempt(b, key)
                    && ChannelMailboxHandle::restart_seed_input(
                        b.context.as_ref().and_then(|c| c.execution.as_ref()),
                    )
            })
    }

    /// Records `nonce` on the greeting the claim launches, before its execution exists, so its
    /// permit knows that execution as its own; a replaced claim or taken greeting records nothing.
    pub fn record_seed_successor(
        &mut self,
        (front, number): (&Front, u64),
        nonce: &str,
    ) -> Result<(), String> {
        if !self.seed_claimed(front, number) {
            return Err(STALE_SEED.into());
        }
        let mut next = self.snapshot.clone();
        for bind in &mut next.items[0].entry.binds {
            let Some(execution) = bind.context.as_mut().and_then(|c| c.execution.as_mut()) else {
                continue;
            };
            if ChannelMailboxHandle::restart_seed_input(Some(&*execution)) {
                execution["metadata"]["restart_seed"]["successor_nonce"] = nonce.into();
            }
        }
        self.commit(next)
    }

    /// Ends the greeting a Herdr user stop closed before any key: its item, binds and claim go
    /// with a cancelled receipt in one commit. Any other authority changes nothing.
    pub fn cancel_seed_not_sent(&mut self, authority: SeedStopAuthority) -> Result<(), String> {
        let mut next = self.snapshot.clone();
        match authority {
            SeedStopAuthority::Claimed { front, number } => {
                if !self.seed_claimed(&front, number) {
                    return Err(STALE_SEED.into());
                }
                next.owe_queued([0], TerminalOutcome::Cancelled, origin::now_ms());
                next.items.remove(0);
            }
            SeedStopAuthority::Reserved { attempt, proof } => {
                if !self.seed_attempt(&attempt) || !proof.herdr_user_stop() {
                    return Err(STALE_SEED.into());
                }
                proof.into_reason(&serde_json::to_value(&attempt).map_err(|e| e.to_string())?)?;
                let head = next.head_injection.take().ok_or(STALE_SEED)?;
                next.owe_attempt(&head, TerminalOutcome::Cancelled, origin::now_ms());
                super::super::retained::remove_members(&mut next, &head)?;
                (next.admission_binds).retain(|b| !of_attempt(b, &attempt));
            }
        }
        self.commit(next)?;
        self.revoke_front();
        self.held = None;
        Ok(())
    }
}

const STALE_SEED: &str = "stale seed settlement";

fn of_attempt(bind: &AdmissionBind, key: &AttemptRef) -> bool {
    matches!(&bind.at, BindAt::Attempt { attempt, .. } if *attempt == key.attempt)
}

/// What lets a Herdr user stop end a greeting: the exact claim before its reserve, or the exact
/// attempt with its not-sent proof after.
pub enum SeedStopAuthority {
    Claimed {
        front: Front,
        number: u64,
    },
    Reserved {
        attempt: AttemptRef,
        proof: crate::services::claude_tui::owner_input::NotSentProof,
    },
}

impl ChannelMailboxHandle {
    pub async fn v2_seed_status(&self, ticket: String) -> Result<SeedStatus, String> {
        let ticket = Ticket::new(&ticket)?;
        self.v2_request(move |slot| Ok(slot.as_ref().ok_or("V2 not adopted")?.seed_status(&ticket)))
            .await
    }

    pub async fn v2_withdraw_seed(&self, ticket: String) -> Result<bool, String> {
        let ticket = Ticket::new(&ticket)?;
        self.v2_request(move |slot| {
            slot.as_mut()
                .ok_or("V2 not adopted")?
                .withdraw_seed(&ticket)
        })
        .await
    }
}

#[cfg(all(test, unix))]
#[path = "restart_seed_tests.rs"]
mod tests;
