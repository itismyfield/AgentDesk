use super::*;
use crate::db::turns::TerminalOutcome;

pub const SOURCE: &str = "agentdesk_restart_seed";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeedStatus {
    Absent,
    Queued,
    Attempt,
    Settled,
    Retained,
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
        self.queued_binds(index)
            .find(|bind| ChannelMailboxHandle::restart_seed_input(bind.execution()))
    }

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
    pub fn prefer_imessage(&mut self, front: &Front) -> Result<bool, String> {
        if self.grant_number_of(front).is_none()
            || self.protected_unit() != 0
            || self.seed_front()
            || self.effort_blocks(None)
        {
            return Ok(false);
        }
        let Some(index) = (0..self.snapshot.items.len()).find(|i| {
            self.waits_for_turn(*i)
                && self.snapshot.queued_binds(*i).any(|b| {
                    b.execution().is_some_and(|v| {
                        v["source"] == "imessage" && v["metadata"]["imessage_channel"].is_object()
                    })
                })
        }) else {
            return Ok(false);
        };
        if index > 0 {
            self.end_episode_for_turn(front)?;
            let mut next = self.snapshot.clone();
            next.items[..=index].rotate_right(1);
            self.commit(next)?;
            self.revoke_front();
            self.held = None;
        }
        Ok(index > 0)
    }

    pub fn restarting(&self, nonce: &str) -> bool {
        self.snapshot
            .queued_seed()
            .and_then(|i| self.snapshot.seed_bind(i))
            .and_then(AdmissionBind::execution)
            .is_some_and(|c| c["metadata"]["restart_seed"]["target_nonce"] == nonce)
    }

    pub(in super::super) fn seed_front(&self) -> bool {
        self.snapshot.seed_bind(0).is_some()
    }

    pub(in super::super) fn protected_unit(&self) -> usize {
        match &self.snapshot.head_injection {
            Some(head) => head.members().count(),
            None if self.front_claim.is_some() => 1 + self.claimed_followers.len(),
            None => 0,
        }
    }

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
        alias.receipt = ticket.receipt_for(whole);
        if next.knows_receipt(&alias.receipt) {
            return Ok(Some(Admitted::Duplicate));
        }
        let receipt = alias.receipt.clone();
        next.items[index].entry.binds.push(alias);
        self.admit_commit(next, Some(receipt))?;
        Ok(Some(Admitted::Duplicate))
    }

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
            if (!history && before.queued_generation != fresh.queued_generation)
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

    fn seed_claimed(&self, front: &Front, number: u64) -> bool {
        self.owns_claim(front, number) && self.seed_front()
    }

    pub fn seed_attempt(&self, key: &AttemptRef) -> bool {
        let head = self.snapshot.head_injection.as_ref();
        head.is_some_and(|head| key.matches(head))
            && self.snapshot.admission_binds.iter().any(|b| {
                b.for_attempt(&key.attempt)
                    && ChannelMailboxHandle::restart_seed_input(b.execution())
            })
    }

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
                if !self.seed_attempt(&attempt) || !proof.hosted_user_stop() {
                    return Err(STALE_SEED.into());
                }
                proof.into_reason(&serde_json::to_value(&attempt).map_err(|e| e.to_string())?)?;
                let head = next.head_injection.take().ok_or(STALE_SEED)?;
                next.owe_attempt(&head, TerminalOutcome::Cancelled, origin::now_ms());
                super::super::retained::remove_members(&mut next, &head)?;
                next.drop_attempt_binds(&attempt.attempt);
            }
        }
        self.commit(next)?;
        self.revoke_front();
        self.held = None;
        Ok(())
    }
}

const STALE_SEED: &str = "stale seed settlement";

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
