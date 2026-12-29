use super::*;
use crate::db::turns::TerminalOutcome;

pub(super) const READINESS_UNPROVEN: &str = "readiness_unproven";

impl Owner {
    pub fn refuse_not_sent(
        &mut self,
        key: &AttemptRef,
        proof: crate::services::claude_tui::owner_input::NotSentProof,
    ) -> Result<(), String> {
        let reason = proof.into_reason(&serde_json::to_value(key).map_err(|e| e.to_string())?)?;
        let mut next = self.snapshot.clone();
        let head = next.head_injection.take_if(|head| key.matches(head));
        let input = head.ok_or("stale refused attempt")?;
        retained::remove_members(&mut next, &input)?;
        let now = origin::now_ms();
        next.owe_attempt(&input, TerminalOutcome::Failed, now);
        let members: Vec<PendingQueueItem> = input.members().cloned().collect();
        next.cancel_refused_continuation(&members);
        let attempt = &key.attempt;
        let automatic = next.ops_attempt(&input);
        next.drop_attempt_binds(attempt);
        next.closed.refuse(RefusedInput {
            input: RefusalKey {
                identity: key.identity.clone(),
                attempt: Some(key.attempt.clone()),
            },
            members: members.iter().map(refused_member).collect(),
            reason,
            notice: NoticeIntent {
                kind: READINESS_UNPROVEN.into(),
                enqueued: automatic,
            },
            refused_at_ms: now,
        });
        self.commit(next)?;
        let (provider, owner) = (&attempt.provider, &attempt.target.owner);
        crate::services::tui_prompt_dedupe::withdraw_injected_steer(
            provider,
            owner,
            &attempt.nonce,
        );
        self.project_slots();
        Ok(())
    }

    pub(super) fn refusal_told(
        &mut self,
        identity: &QueueIdentity,
        attempt: Option<&AttemptIdentity>,
    ) -> Option<Result<(), String>> {
        let mut next = self.snapshot.clone();
        let entry = next
            .closed
            .refusals_mut()
            .filter(|r| &r.input.identity == identity && r.input.attempt.as_ref() == attempt)
            .min_by_key(|r| r.notice.enqueued)?;
        if entry.notice.enqueued {
            return Some(Ok(()));
        }
        entry.notice.enqueued = true;
        Some(self.commit(next))
    }
}

#[cfg(unix)]
impl Owner {
    pub(crate) fn replay_evidence(&mut self, now: u64) -> Result<ReplayEvidence, String> {
        self.recover()?;
        Ok(self.snapshot.replay_evidence(now))
    }
}

impl SnapshotV2 {
    pub(super) fn replay_evidence(&self, now: u64) -> ReplayEvidence {
        let mut closed = self.closed.clone();
        closed.expire(now);
        let ids = |identity: &QueueIdentity| {
            (identity.sources.iter().map(|s| s.message_id)).collect::<Vec<_>>()
        };
        let settled: std::collections::BTreeSet<u64> =
            closed.terminals().flat_map(|t| ids(&t.identity)).collect();
        let refused = closed.refusals().flat_map(|r| &r.members);
        let held = (self.held_sources().owed.into_iter())
            .chain(refused.flat_map(|member| ids(&member.identity)))
            .chain(settled.iter().copied())
            .collect();
        use crate::services::tui_input::human_frame::history::{frame_digests, submitted_frame};
        use sha2::{Digest, Sha256};
        let mut pastes = std::collections::BTreeMap::new();
        for input in self.live_attempts() {
            let (Some(attempt), Some(payload)) = (&input.attempt, &input.payload) else {
                continue;
            };
            let text = submitted_frame(&attempt.provider, &payload.frame);
            if text.as_ref() != payload.frame.as_str() {
                let raw = Sha256::digest(&payload.frame).into();
                let (digest, class) = frame_digests(&text);
                pastes.insert(attempt.nonce.clone(), (raw, digest, class));
            }
        }
        ReplayEvidence {
            held,
            settled,
            pastes,
        }
    }
}

pub(super) fn refused_member(item: &PendingQueueItem) -> RefusedMember {
    RefusedMember {
        identity: sources::identity(item),
        fingerprint: source_admission::original_digest(item),
    }
}

impl Closed {
    pub(super) fn refuse_replay(&mut self, item: &PendingQueueItem, now: u64) {
        use crate::services::tui_input::input_key::is_discord_key;
        let identity = sources::identity(item);
        if identity
            .sources
            .iter()
            .all(|s| is_discord_key(s.message_id))
        {
            return;
        }
        let mut notice = NoticeIntent {
            kind: String::new(),
            enqueued: true,
        };
        notice.mark_cleared();
        self.refuse(RefusedInput {
            input: RefusalKey {
                identity,
                attempt: None,
            },
            members: vec![refused_member(item)],
            reason: "original_removed".into(),
            notice,
            refused_at_ms: now,
        });
    }
}

impl SnapshotV2 {
    pub(super) fn cancel_refused_continuation(&mut self, members: &[PendingQueueItem]) {
        if let Some(intent) = self.effort_restart.as_mut()
            && intent.continuation.as_ref().is_some_and(|c| {
                (members.iter()).any(|item| source_admission::same_original(item, &c.original))
            })
        {
            intent.cancelled = true;
            intent.continuation = None;
        }
    }
}
