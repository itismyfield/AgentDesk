use std::sync::{Arc, Weak};

use serenity::model::id::{ChannelId, MessageId};

use super::SharedData;
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::turn_orchestrator::ChannelMailboxSnapshot;

pub(super) type GuardedFinishResidues = dashmap::DashMap<ChannelId, GuardedFinishResidue>;

impl super::TurnFinalizer {
    pub const fn guarded_finish_residues(&self) -> &GuardedFinishResidues {
        &self.guarded_finish_residues
    }
}

pub fn handle_idle_queue_guard_skip(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    snapshot: &ChannelMailboxSnapshot,
) {
    if super::super::idle_queue_snapshot_has_pending_or_marker_backlog(
        shared, provider, channel_id, snapshot,
    ) {
        tracing::warn!(
            channel_id = channel_id.get(),
            provider = provider.as_str(),
            queue_depth = snapshot.intervention_queue.len(),
            active_user_message_id = ?snapshot.active_user_message_id,
            residue_recorded = shared.turn_finalizer.guarded_finish_residues().contains_key(&channel_id),
            "KICKOFF: queue preserved until owner release"
        );
    }
}

/// A guarded finalize that could not release the mailbox owner it observed.
///
/// This is deliberately richer than a log line: the actor reconciler keeps
/// retrying the exact observed owner and health can distinguish residual
/// foreground ownership from ordinary queued work. Missing episode nonces are
/// fail-closed and therefore never authorize a release on their own.
///
/// KNOWN GAP (#5068 r2, deliberate): in-memory only, so a dcserver restart
/// drops any residue awaiting recovery. Restart rebuilds mailbox state from the
/// persisted inflight rows, so it does not strand the mailbox; what is lost is
/// the skip reason and owner identity #5068 §1 asked to keep durable. Follow-up
/// work, not smuggled into this fix.
#[derive(Clone, Debug)]
pub struct GuardedFinishResidue {
    pub expected_user_msg_id: u64,
    pub active_user_msg_id: u64,
    pub generation: u64,
    pub provider: ProviderKind,
    pub terminal_turn_nonce: Option<String>,
    pub active_turn_nonce: Option<String>,
    pub observed_before: std::time::Instant,
    pub allow_completion_cleanup: bool,
    pub terminal_was_cancel: bool,
    pub cancelled_actor: Option<Weak<CancelToken>>,
}

impl GuardedFinishResidue {
    pub const fn reason(&self) -> &'static str {
        if self.cancelled_actor.is_some() {
            "cancelled_waiting_for_idle"
        } else {
            "active_owner_identity_mismatch"
        }
    }

    /// Does `snapshot` still show the exact foreground owner this residue
    /// recorded? A successor can reuse a Discord message id during recovery, so
    /// the nonce is mandatory alongside the id.
    pub fn matches_observed_owner(&self, snapshot: &ChannelMailboxSnapshot) -> bool {
        snapshot.cancel_token.as_ref().is_some_and(|token| {
            self.cancelled_actor
                .as_ref()
                .is_none_or(|actor| actor.ptr_eq(&Arc::downgrade(token)))
        }) && snapshot.active_user_message_id.map(|id| id.get()) == Some(self.active_user_msg_id)
            && snapshot.active_turn_nonce == self.active_turn_nonce
    }

    pub(super) fn foreign_terminal(&self) -> bool {
        matches!((self.terminal_turn_nonce.as_deref(), self.active_turn_nonce.as_deref()),
            (Some(a), Some(b)) if !a.is_empty() && !b.is_empty() && a != b)
    }

    pub(in crate::services::discord) fn owns_release(
        &self,
        snapshot: &ChannelMailboxSnapshot,
    ) -> bool {
        self.matches_observed_owner(snapshot) && !self.foreign_terminal()
    }

    /// The recorded terminal provably belongs to the SAME episode the mailbox
    /// still anchors. Fail-closed: an absent or empty terminal nonce proves
    /// nothing, including against an owner that itself has no nonce.
    pub(super) fn same_terminal_episode(&self, snapshot: &ChannelMailboxSnapshot) -> bool {
        self.terminal_turn_nonce
            .as_deref()
            .filter(|nonce| !nonce.is_empty())
            .is_some_and(|terminal_nonce| {
                snapshot.active_turn_nonce.as_deref() == Some(terminal_nonce)
            })
    }

    /// #5068 r2 — THE release-authority question, asked in exactly one place.
    /// The reconciler ACTS on it and health REPORTS it; a second spelling is the
    /// #5052 failure mode (health once read `None`/`None` nonces as "same
    /// episode", fail-open, where this is fail-closed).
    pub fn release_authorized(&self, snapshot: &ChannelMailboxSnapshot) -> bool {
        self.same_terminal_episode(snapshot)
            || snapshot
                .cancel_token
                .as_ref()
                .is_some_and(|token| token.cancelled.load(std::sync::atomic::Ordering::Relaxed))
    }
}

pub(super) async fn observe_cancelled(
    shared: &Arc<SharedData>,
    provider: ProviderKind,
    channel: ChannelId,
    token: Arc<CancelToken>,
) {
    let observed_before = std::time::Instant::now();
    let snapshot = super::super::mailbox_snapshot(shared, channel).await;
    let Some(id) = snapshot.active_user_message_id.map(|id| id.get()) else {
        return;
    };
    let owners = shared.turn_finalizer.guarded_finish_residues();
    if snapshot
        .cancel_token
        .as_ref()
        .is_none_or(|current| !Arc::ptr_eq(current, &token))
        || owners
            .get(&channel)
            .is_some_and(|owner| owner.owns_release(&snapshot))
    {
        return;
    }
    owners.insert(
        channel,
        GuardedFinishResidue {
            expected_user_msg_id: id,
            active_user_msg_id: id,
            generation: shared.restart.current_generation,
            provider,
            terminal_turn_nonce: None,
            active_turn_nonce: snapshot.active_turn_nonce,
            observed_before,
            allow_completion_cleanup: false,
            terminal_was_cancel: true,
            cancelled_actor: Some(Arc::downgrade(&token)),
        },
    );
}

/// Release the exact residual episode after the reconciler has proved it
/// terminal. The mailbox actor rechecks owner id, episode nonce, and the
/// pre-observation start cutoff atomically, closing both the different-id and
/// same-id-successor races before it removes the token.
pub(super) async fn release(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    residue: &GuardedFinishResidue,
    snapshot: &ChannelMailboxSnapshot,
) -> bool {
    let owned_role_override = super::cleanup::snapshot_role_override(shared, channel_id);
    use super::super::mailbox_finish::mailbox_finish_turn_if_matches_episode_started_before_with_actor_without_completion as finish_episode;
    let finish = finish_episode(
        shared,
        &residue.provider,
        channel_id,
        MessageId::new(residue.active_user_msg_id),
        residue.active_turn_nonce.clone(),
        residue.observed_before,
        snapshot.cancel_token.clone(),
    )
    .await;
    let Some(token) = finish.removed_token.as_ref() else {
        return false;
    };

    if residue.allow_completion_cleanup && !residue.terminal_was_cancel {
        token.mark_completion_cleanup();
    }
    token
        .cancelled
        .store(true, std::sync::atomic::Ordering::Relaxed);
    use super::super::turn_completion_events::{
        TurnCompletionEvent, publish_turn_completion_event,
    };
    let pending = finish.has_pending || snapshot.holds_input();
    let provider = &residue.provider;
    super::cleanup::terminal_release::after_release(
        shared,
        provider,
        channel_id,
        pending,
        owned_role_override,
    )
    .await;
    let id = Some(residue.active_user_msg_id);
    let event = if residue.cancelled_actor.is_some() && snapshot.v2_queue.is_some() {
        if pending {
            super::super::queue_io::input_owner::closed::closed(
                shared,
                provider,
                channel_id,
                "cancelled_idle",
            );
        }
        TurnCompletionEvent::mailbox_released(channel_id, id)
    } else {
        TurnCompletionEvent::queue_eligible(channel_id, id)
    };
    publish_turn_completion_event(shared, event);
    true
}
