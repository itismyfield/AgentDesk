use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use poise::serenity_prelude as serenity;
use serenity::{ChannelId, MessageId, UserId};
use tokio::sync::{mpsc, oneshot};

use crate::services::provider::cancel_token_claude_interrupt::StopCancel;
use crate::services::provider::{CancelToken, ProviderKind};

// #3293: non-creating registry lookup + operator-gated idle-entry purge.
mod actor_lifetime;
mod claim_observation;
mod clear_channel;
mod closed_verdict;
pub mod effort_intent;
mod episode_identity;
mod headless_start;
mod herdr_user_stop;
#[cfg(unix)]
mod http_terminate;
mod inbound_order;
mod incarnation;
#[cfg(test)]
mod injected_inputs;
mod intervention;
mod lease_release;
#[cfg(any(test, feature = "test-support"))]
#[path = "turn_orchestrator/mailbox_unreachable_tests/health_barrier_tests.rs"]
mod mailbox_fixture;
mod mailbox_observation;
#[cfg(test)]
mod mailbox_unreachable_tests;
pub mod native_settlement;
#[cfg(unix)]
pub use http_terminate::{Expected, HttpTerminate, Released};
pub use mailbox_observation::MailboxObservationFailure;
pub mod checked_purge;
mod pending_queue_persistence;
pub mod queued_head;
mod recovery_kickoff;
#[cfg(test)]
mod recovery_kickoff_tests;
pub mod registry_purge;
pub(crate) use registry_purge::PurgeQueueResult;
#[cfg(unix)]
pub use retired_exclusion::RetiredExclusion;
mod remint_fence;
mod reply_results;
#[cfg(unix)]
mod retired_exclusion;
pub mod retry_prompt_codec;
mod source_generation;
mod turn_finished_signal;
pub use actor_lifetime::RecoveryDoneSignal;
pub use claim_observation::ClaimObservation;
#[cfg(any(test, feature = "test-support"))]
pub use claim_observation::RECENT_CLAIMS_CAP;
pub use episode_identity::TokenFinish;
use episode_identity::matching_cancel_token;
pub use headless_start::{
    HeadlessTurnStartError, HeadlessTurnStartOutcome, HeadlessTurnStartStatus,
};
pub use inbound_order::TurnAdmissionOrder;
pub use intervention::{Intervention, InterventionMode, SourceMessageTextSegment};
use lease_release::release_active_turn_anchor;
#[cfg(unix)]
pub use pending_queue_persistence::v2_channels;
pub use pending_queue_persistence::{
    PendingQueueItem, channel_queue_files_present,
    cleanup_stale_pending_queue_tmp_files_all_tokens, joined_intervention, pending_queue_file_path,
    pending_queue_item_to_intervention,
};
pub use pending_queue_persistence::{
    boot_queue_channels, persisted_holds_input, read_catalog, read_channel_queue,
    report_queue_recovery, v2_held_sources,
};
#[cfg(test)]
use pending_queue_persistence::{
    cleanup_stale_pending_queue_tmp_files_in_dir, cleanup_stale_pending_queue_tmp_files_under_root,
};
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use queued_head::BindingIntent;
#[cfg(unix)]
pub use queued_head::PreKeyPin;
pub use queued_head::QueueIdentity;
#[cfg(unix)]
pub use queued_head::RetryWaitCause;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use queued_head::assert_original_and_ticket_kept;
pub use queued_head::{
    DecisionHeld, OwedDrop, RESTART_SEED_SOURCE, SeedStatus, SeedStopAuthority, TurnBind, Waiting,
    live_origins, v2_queue, waiting_origin,
};
#[cfg(unix)]
pub mod restart_operation;
/// An owner's queue front: its slot's ticket and the original.
pub type OwnerFront = (Option<String>, PendingQueueItem);
pub use recovery_kickoff::RecoveryKickoffResult;
use recovery_kickoff::kickoff_refusal;
pub use reply_results::{
    HasPendingSoftQueueResult, QueuePersistenceFailure, RestartDrainAllResult, RestartDrainResult,
    TryStartTurnResult,
};
pub use source_generation::{QueuedRoute, SourceMessageQueuedGeneration};
pub(crate) use turn_finished_signal::TurnFinishedSignal;
use turn_finished_signal::{
    GLOBAL_TURN_FINISHED_SIGNALS, mark_turn_finished_signal_done, reset_turn_finished_signal,
    turn_finished_signal,
};

pub const MAX_INTERVENTIONS_PER_CHANNEL: usize = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueExitKind {
    Cancelled,
    Superseded,
    // #4260 dual r1: capacity-cap eviction (head drop-oldest + requeue tail
    // drain) — the only genuine input-loss vector. Kept distinct from the
    // benign `Superseded` producers (Clear full drain, active-source purge)
    // because only `Overflow` is dead-lettered + channel-notified by the sink.
    Overflow,
}

#[derive(Clone, Debug)]
pub struct QueueExitEvent {
    pub intervention: Intervention,
    pub kind: QueueExitKind,
}

impl QueueExitEvent {
    fn new(intervention: Intervention, kind: QueueExitKind) -> Self {
        Self { intervention, kind }
    }
}

fn join_source_text_segments(segments: &[SourceMessageTextSegment]) -> String {
    let mut text = String::new();
    for segment in segments {
        if segment.text.is_empty() {
            continue;
        }
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&segment.text);
    }
    text
}

#[derive(Clone, Debug)]
pub struct QueuePersistenceContext {
    pub provider: ProviderKind,
    pub token_hash: String,
    pub(crate) dispatch_role_override: Option<u64>,
}

impl QueuePersistenceContext {
    pub fn new(
        provider: &ProviderKind,
        token_hash: &str,
        dispatch_role_override: Option<u64>,
    ) -> Self {
        Self {
            provider: provider.clone(),
            token_hash: token_hash.to_string(),
            dispatch_role_override,
        }
    }
}

#[derive(Clone, Default)]
pub struct ChannelMailboxSnapshot {
    pub cancel_token: Option<Arc<CancelToken>>,
    pub active_request_owner: Option<UserId>,
    pub active_user_message_id: Option<MessageId>,
    pub active_turn_nonce: Option<String>,
    /// #3167 — priority class of the active-turn slot. `UserOrAgent` (default)
    /// when idle or carrying a real user/agent turn; background variants cover
    /// monitor relay / self-paced TUI loop ownership. Lets the kickoff snapshot
    /// gate treat a background turn as non-blocking while preserving a distinct
    /// monitor marker for reclaim policy.
    pub active_turn_kind: ActiveTurnKind,
    pub v2_queue: Option<(usize, bool)>,
    #[cfg(unix)]
    pub v2_front: Option<queued_head::v2_types::FrontState>,
    pub active_absorbed_source_ids: Vec<MessageId>,
    pub claim_observation: ClaimObservation,
    pub recovery_started_at: Option<Instant>,
    /// #1031: wall-clock instant the current active turn began (UTC). Set by
    /// the mailbox actor whenever `cancel_token` transitions from `None` to
    /// `Some`; cleared on finalize / clear. Idle detector uses this as a
    /// freshness anchor so the banner doesn't fire within the first poll of
    /// a brand-new turn.
    pub turn_started_at: Option<DateTime<Utc>>,
}

impl ChannelMailboxSnapshot {
    /// The snapshot of a channel with no registered actor.
    pub fn no_actor(channel_id: ChannelId) -> Self {
        Self {
            claim_observation: ClaimObservation::no_actor(channel_id),
            ..Self::default()
        }
    }
}

impl ChannelMailboxSnapshot {
    pub fn queue_depth(&self) -> usize {
        self.v2_queue.map_or(0, |q| q.0)
    }
}

#[derive(Default)]
pub struct FinishTurnResult {
    pub removed_token: Option<Arc<CancelToken>>,
    pub has_pending: bool,
    pub mailbox_online: bool,
    pub queue_exit_events: Vec<QueueExitEvent>,
    // Carries a real `persist_queue_or_restore` failure on the finish-turn path;
    // part of the uniform queue-mutation result contract. No caller consumes it
    // yet, but it is written with genuine error info so it is kept rather than
    // silently dropped.
    #[allow(dead_code)]
    pub persistence_error: Option<String>,
}

#[derive(Default)]
pub struct ClearChannelResult {
    pub removed_token: Option<Arc<CancelToken>>,
    pub queue_exit_events: Vec<QueueExitEvent>,
    /// #6035: every inbound id this clear discarded (active, reservation, queue), read in-actor.
    pub discarded_message_ids: Vec<MessageId>,
    pub retained_message_ids: Vec<MessageId>,
    /// The writes that needed their retry or never landed; the clear itself always commits.
    pub persistence: clear_channel::ClearPersistence,
    /// The waiting inputs this clear removed, for a full cancel's own 🚫 and audit rows.
    pub removed_inputs: Vec<Intervention>,
}

#[derive(Default)]
pub struct CancelActiveTurnResult {
    pub token: Option<Arc<CancelToken>>,
    pub already_stopping: bool,
}

enum_labels!(
    /// #2728: identifies which guard in `enqueue_intervention` produced an
    /// `enqueued = false` outcome. Callers surface this through the producer-exit
    /// diagnostic JSON so the next adk-cc-style incident is one log line away from
    /// path A / B / C classification instead of code-only inference.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum EnqueueRefusalReason {
        /// A claim since the classifying snapshot may speak for a source.
        ClaimedSinceObservation => "claimed_since_observation",
        /// The incoming `message_id` is already present in some queued entry's
        /// `source_message_ids` — duplicate insert from a re-entry or rehydrated
        /// queue.
        SourceIdAlreadyQueued => "source_id_already_queued",
        /// An explicit clear discarded at least one of this input's original sources.
        SupersededByClear => "superseded_by_clear",
        /// The `ChannelMailboxHandle` could not reach the mailbox actor (mpsc
        /// closed or oneshot dropped). Surfaced only at the handle layer.
        ActorUnreachable => "actor_unreachable",
        RecoveryQueueFull => "recovery_queue_full",
    }
    pub fn as_str(self) -> &'static str
);

/// A legacy first match or a user's selection, whose primary must name one original.
#[derive(Clone, Debug)]
pub enum QueuedCancelTarget {
    FirstMatch(MessageId),
    SingleSelection(MessageId),
    Origin(String),
}

tokio::task_local! {
    pub static FENCED_EXECUTION: MessageId;
}

pub fn fenced_execution() -> Option<MessageId> {
    FENCED_EXECUTION.try_with(|id| *id).ok()
}

impl From<MessageId> for QueuedCancelTarget {
    fn from(id: MessageId) -> Self {
        Self::FirstMatch(id)
    }
}

#[derive(Default)]
pub struct CancelQueuedMessageResult {
    pub removed: Option<Intervention>,
    pub queue_exit_events: Vec<QueueExitEvent>,
    // Uniform queue-mutation persistence-result surface; no consumer yet.
    // See `FinishTurnResult`.
    #[allow(dead_code)]
    pub persistence_error: Option<String>,
}

/// The mailbox actor is gone (its task ended), so whatever it would have
/// answered — including "no active turn" — was never observed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MailboxUnreachable;

#[derive(Clone)]
pub struct ChannelMailboxHandle {
    sender: mpsc::UnboundedSender<ChannelMailboxMsg>,
    /// This incarnation's own signal, so follow-up to an accepted request never
    /// reaches a successor minted by a purge.
    recovery_done: Arc<RecoveryDoneSignal>,
}

impl ChannelMailboxHandle {
    pub fn is_closed(&self) -> bool {
        self.sender.is_closed()
    }

    fn request<T, B: FnOnce(oneshot::Sender<T>) -> ChannelMailboxMsg>(
        &self,
        build: B,
    ) -> impl Future<Output = Result<T, MailboxUnreachable>> + use<T, B> {
        let (reply_tx, reply_rx) = oneshot::channel();
        let sent = self.sender.send(build(reply_tx)).is_ok();
        async move {
            if !sent {
                return Err(MailboxUnreachable);
            }
            reply_rx.await.map_err(|_| MailboxUnreachable)
        }
    }

    pub async fn snapshot(&self) -> ChannelMailboxSnapshot {
        self.try_snapshot().await.unwrap_or_default()
    }

    pub async fn has_active_turn(&self) -> Result<bool, MailboxUnreachable> {
        self.request(|reply| ChannelMailboxMsg::HasActiveTurn { reply })
            .await
    }

    pub async fn cancel_token(&self) -> Result<Option<Arc<CancelToken>>, MailboxUnreachable> {
        self.request(|reply| ChannelMailboxMsg::CancelToken { reply })
            .await
    }

    async fn cancel_turn(&self, target: CancelTarget, reason: String) -> CancelActiveTurnResult {
        self.request(|reply| ChannelMailboxMsg::CancelActiveTurn {
            target,
            reason,
            reply,
        })
        .await
        .unwrap_or_default()
    }

    pub async fn cancel_active_turn_with_reason(&self, reason: String) -> CancelActiveTurnResult {
        self.cancel_turn(CancelTarget::Active, reason).await
    }

    pub async fn cancel_active_turn_if_current_with_reason(
        &self,
        expected_token: Arc<CancelToken>,
        reason: String,
    ) -> CancelActiveTurnResult {
        self.cancel_turn(CancelTarget::Current(expected_token), reason)
            .await
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn cancel_active_turn_if_user_message_with_reason(
        &self,
        expected_user_message_id: MessageId,
        reason: String,
    ) -> CancelActiveTurnResult {
        self.cancel_turn(CancelTarget::Message(expected_user_message_id), reason)
            .await
    }

    /// #3167 — atomically cancel the active turn IFF it is a *background* turn
    /// (monitor relay / self-paced TUI loop). Returns `true` ONLY when this call
    /// performs a NEW cancel (a background turn held the slot and was not already
    /// cancelling); returns `false` when the slot is idle, holds a real
    /// user/agent turn (left untouched), OR already holds an already-cancelling
    /// background turn (no-op). #3167 BLOCKER-1: the already-cancelling `false`
    /// is what stops the caller's immediate re-kick from hot-looping while the
    /// background finalizer drains the slot. Replaces the racy
    /// `active_turn_kind()`-read-then-`cancel_active_turn_with_reason()`
    /// sequence in the idle-queue dequeue gate: the actor observes the kind
    /// check and the cancel flip as one serialized step, so a real user turn
    /// that starts after the background turn finalizes is never aborted by a
    /// stale supersede.
    pub async fn cancel_active_background_turn_if_current(&self) -> bool {
        self.request(|reply| ChannelMailboxMsg::CancelActiveBackgroundTurnIfCurrent { reply })
            .await
            .unwrap_or(false)
    }

    pub fn try_start_turn_kinded_with_persistence(
        &self,
        cancel_token: Arc<CancelToken>,
        request_owner: UserId,
        user_message_id: MessageId,
        turn_kind: ActiveTurnKind,
        admission_order: TurnAdmissionOrder,
        persistence: QueuePersistenceContext,
    ) -> impl Future<Output = TryStartTurnResult> + use<> {
        self.try_start_turn_kinded_result(
            cancel_token,
            request_owner,
            user_message_id,
            turn_kind,
            admission_order,
            Some(persistence),
        )
    }

    fn try_start_turn_kinded_result(
        &self,
        cancel_token: Arc<CancelToken>,
        request_owner: UserId,
        user_message_id: MessageId,
        turn_kind: ActiveTurnKind,
        admission_order: TurnAdmissionOrder,
        persistence: Option<QueuePersistenceContext>,
    ) -> impl Future<Output = TryStartTurnResult> + use<> {
        let started = self.request(move |reply| ChannelMailboxMsg::TryStartTurn {
            cancel_token,
            request_owner,
            user_message_id,
            turn_kind,
            admission_order,
            fence_episode: None,
            owner_front: None,
            persistence,
            reply,
        });
        async move { started.await.unwrap_or_default() }
    }

    /// The owner's claimed front starting its turn behind queued inbound work.
    pub async fn try_start_owner_front(
        &self,
        (cancel_token, request_owner): (Arc<CancelToken>, UserId),
        front: OwnerFront,
        persistence: QueuePersistenceContext,
    ) -> TryStartTurnResult {
        self.request(|reply| ChannelMailboxMsg::TryStartTurn {
            cancel_token,
            request_owner,
            user_message_id: MessageId::new(front.1.message_id),
            turn_kind: ActiveTurnKind::UserOrAgent,
            admission_order: TurnAdmissionOrder::BehindQueue,
            fence_episode: None,
            owner_front: Some(front),
            persistence: Some(persistence),
            reply,
        })
        .await
        .unwrap_or_default()
    }

    /// #3167 — true only when a *real* (non-background) active turn holds the
    /// slot. Distinct from [`Self::has_active_turn`], which reports any active
    /// turn (background included) and whose semantics 30+ callers rely on.
    pub async fn has_blocking_active_turn(&self) -> Result<bool, MailboxUnreachable> {
        self.request(|reply| ChannelMailboxMsg::HasBlockingActiveTurn { reply })
            .await
    }

    pub async fn recovery_kickoff(
        &self,
        cancel_token: Arc<CancelToken>,
        request_owner: UserId,
        user_message_id: Option<MessageId>,
    ) -> RecoveryKickoffResult {
        self.request(|reply| ChannelMailboxMsg::RecoveryKickoff {
            cancel_token,
            request_owner,
            user_message_id,
            reply,
        })
        .await
        .unwrap_or(RecoveryKickoffResult::Unavailable)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn clear_recovery_marker(&self) {
        let _ = self.clear_recovery_marker_or_refused().await;
    }

    pub async fn has_pending_soft_queue(
        &self,
        persistence: QueuePersistenceContext,
    ) -> HasPendingSoftQueueResult {
        self.request(|reply| ChannelMailboxMsg::HasPendingSoftQueue { persistence, reply })
            .await
            .unwrap_or(HasPendingSoftQueueResult {
                has_pending: false,
                queue_exit_events: Vec::new(),
                persistence_error: None,
            })
    }

    pub async fn cancel_queued_primary_message(
        &self,
        target: impl Into<QueuedCancelTarget>,
        persistence: QueuePersistenceContext,
    ) -> CancelQueuedMessageResult {
        self.request(|reply| ChannelMailboxMsg::CancelQueuedPrimaryMessage {
            target: target.into(),
            persistence,
            reply,
        })
        .await
        .unwrap_or(CancelQueuedMessageResult {
            removed: None,
            queue_exit_events: Vec::new(),
            persistence_error: Some("mailbox unreachable".into()),
        })
    }

    pub async fn finish_turn(&self, persistence: QueuePersistenceContext) -> FinishTurnResult {
        self.request(|reply| ChannelMailboxMsg::FinishTurn { persistence, reply })
            .await
            .unwrap_or_default()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn hard_stop(&self) -> FinishTurnResult {
        self.request(|reply| ChannelMailboxMsg::HardStop { reply })
            .await
            .unwrap_or_default()
    }

    pub async fn finish_cancelled_turn(&self) -> FinishTurnResult {
        self.request(|reply| ChannelMailboxMsg::FinishCancelledTurn { reply })
            .await
            .unwrap_or_default()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn clear(&self, persistence: QueuePersistenceContext) -> ClearChannelResult {
        self.clear_or_refused(persistence).await.unwrap_or_default()
    }

    /// #2706: queue-only purge. Drains the intervention queue without
    /// touching the active `cancel_token`, so a turn that entered the
    /// mailbox between a sibling force-kill and this call is not
    /// collaterally cancelled.
    ///
    /// #3029(D): `clear_cancelled_active_anchor=true` additionally releases the
    /// active-turn anchor when its token is already `cancelled` (force purge),
    /// so a force cancel does not leave a stale anchor that blocks the next
    /// dispatch. Pass `false` for a pure queue drain.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn purge_queue(
        &self,
        persistence: QueuePersistenceContext,
        clear_cancelled_active_anchor: bool,
    ) -> PurgeQueueResult {
        self.try_purge_queue(persistence, clear_cancelled_active_anchor)
            .await
            .unwrap_or_default()
    }

    pub async fn restart_drain(&self, persistence: QueuePersistenceContext) -> RestartDrainResult {
        self.request(|reply| ChannelMailboxMsg::RestartDrain { persistence, reply })
            .await
            .unwrap_or(RestartDrainResult {
                queued_count: 0,
                persistence_error: None,
            })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn age_active_turn_for_test(&self, age: Duration) {
        let _ = self
            .request(|reply| ChannelMailboxMsg::AgeActiveTurnForTest { age, reply })
            .await;
    }
}

struct MailboxRegistration {
    sender: mpsc::WeakUnboundedSender<ChannelMailboxMsg>,
    recovery_done: std::sync::Weak<RecoveryDoneSignal>,
}

static MAILBOXES: std::sync::LazyLock<dashmap::DashMap<ChannelId, MailboxRegistration>> =
    std::sync::LazyLock::new(dashmap::DashMap::new);

#[derive(Clone, Default)]
pub struct ChannelMailboxRegistry {
    handles: Arc<dashmap::DashMap<ChannelId, ChannelMailboxHandle>>,
    remint_fences: Arc<dashmap::DashMap<ChannelId, remint_fence::FenceCell>>,
}

impl ChannelMailboxRegistry {
    pub fn global_handle(channel_id: ChannelId) -> Option<ChannelMailboxHandle> {
        let entry = MAILBOXES.get(&channel_id)?;
        Some(ChannelMailboxHandle {
            sender: entry.sender.upgrade()?,
            recovery_done: entry.recovery_done.upgrade()?,
        })
    }

    pub fn turn_finished(&self, channel_id: ChannelId) -> Arc<TurnFinishedSignal> {
        turn_finished_signal(channel_id)
    }

    pub async fn restart_drain_all(
        &self,
        provider: &ProviderKind,
        token_hash: &str,
    ) -> RestartDrainAllResult {
        let handles: Vec<_> = self
            .handles
            .iter()
            .map(|entry| (*entry.key(), entry.value().clone()))
            .collect();
        let mut queued_total = 0usize;
        let mut persistence_errors = Vec::new();
        for (channel_id, handle) in handles {
            let persistence = QueuePersistenceContext::new(provider, token_hash, None);
            let result = handle.restart_drain(persistence).await;
            queued_total += result.queued_count;
            if let Some(error) = result.persistence_error {
                persistence_errors.push(QueuePersistenceFailure { channel_id, error });
            }
        }
        RestartDrainAllResult {
            queued_count: queued_total,
            persistence_errors,
        }
    }
}

enum CancelTarget {
    Active,
    Current(Arc<CancelToken>),
    HerdrStop(Arc<CancelToken>),
    #[cfg(any(test, feature = "test-support"))]
    Message(MessageId),
}

enum ChannelMailboxMsg {
    Snapshot {
        reply: oneshot::Sender<ChannelMailboxSnapshot>,
    },
    HasActiveTurn {
        reply: oneshot::Sender<bool>,
    },
    /// #3167 — true only when a non-background active turn holds the slot.
    HasBlockingActiveTurn {
        reply: oneshot::Sender<bool>,
    },
    CancelToken {
        reply: oneshot::Sender<Option<Arc<CancelToken>>>,
    },
    CancelActiveTurn {
        target: CancelTarget,
        reason: String,
        reply: oneshot::Sender<CancelActiveTurnResult>,
    },
    /// A user stop's cancel while `expected_token` is current, decided under its Herdr slot.
    CancelActiveTurnIfCurrentUnlessHerdr {
        expected_token: Arc<CancelToken>,
        reason: String,
        reply: oneshot::Sender<StopCancel>,
    },
    /// #3167 — atomic, kind-guarded cancel of a *background* active turn. The
    /// idle-queue dequeue gate uses this to supersede a background relay/loop
    /// turn without the TOCTOU window of a separate `active_turn_kind()` read
    /// followed by an unguarded cancel: between that read and the cancel the
    /// background turn could finalize and a real user turn start, and the
    /// unguarded cancel would then abort the real turn. The actor performs the
    /// `is_background` check and the cancel flip as a single serialized step.
    /// Replies `true` when a background turn was cancelled, `false` otherwise
    /// (idle slot, or a real user/agent turn holds the slot — left untouched).
    CancelActiveBackgroundTurnIfCurrent {
        reply: oneshot::Sender<bool>,
    },
    TryStartTurn {
        cancel_token: Arc<CancelToken>,
        request_owner: UserId,
        user_message_id: MessageId,
        /// #3167 — priority class to record on the success branch.
        turn_kind: ActiveTurnKind,
        /// #5937 — whether this claim may overtake queued inbound work.
        admission_order: TurnAdmissionOrder,
        /// `Some(n)`: refuse, in this same step, when `remint_fence` refuses
        /// episode `(user_message_id, n)` — the row's, not the token installed.
        fence_episode: Option<Option<String>>,
        /// The owner's claimed front this start presents; only it passes a V2 owner's check.
        owner_front: Option<OwnerFront>,
        persistence: Option<QueuePersistenceContext>,
        reply: oneshot::Sender<TryStartTurnResult>,
    },
    RecoveryKickoff {
        cancel_token: Arc<CancelToken>,
        request_owner: UserId,
        user_message_id: Option<MessageId>,
        reply: oneshot::Sender<RecoveryKickoffResult>,
    },
    ClearRecoveryMarker {
        reply: closed_verdict::VerdictReply<()>,
    },
    HasPendingSoftQueue {
        persistence: QueuePersistenceContext,
        reply: oneshot::Sender<HasPendingSoftQueueResult>,
    },
    CancelQueuedPrimaryMessage {
        target: QueuedCancelTarget,
        persistence: QueuePersistenceContext,
        reply: oneshot::Sender<CancelQueuedMessageResult>,
    },
    FinishTurn {
        persistence: QueuePersistenceContext,
        reply: oneshot::Sender<FinishTurnResult>,
    },
    FinishTurnIfToken {
        expected: Option<Arc<CancelToken>>,
        persistence: QueuePersistenceContext,
        reply: oneshot::Sender<TokenFinish>,
    },
    /// #3016 — identity-guarded finish. Only finalizes the active turn IF the
    /// mailbox's CURRENT `active_user_message_id` matches
    /// `expected_user_message_id`. Closes the wrong-turn race: a stale /
    /// channel-only terminal arriving after a turn finalized but before the
    /// next turn's `try_start_turn` (or after ledger GC) must NOT release the
    /// NEWER turn's token or decrement `global_active`. On mismatch this is a
    /// no-op that returns `removed_token = None`, leaving the live turn intact.
    FinishTurnIfMatches {
        request: Box<episode_identity::FinishIfMatches>,
        reply: oneshot::Sender<FinishTurnResult>,
    },
    #[cfg(any(test, feature = "test-support"))]
    HardStop {
        reply: oneshot::Sender<FinishTurnResult>,
    },
    FinishCancelledTurn {
        reply: oneshot::Sender<FinishTurnResult>,
    },
    Clear {
        persistence: QueuePersistenceContext,
        active: clear_channel::ActivePolicy,
        reply: closed_verdict::VerdictReply<ClearChannelResult>,
    },
    /// #2706: drain the intervention queue without touching the active
    /// `cancel_token`. Used by `cancel_turn(force=true)` so the in-memory
    /// channel mailbox is emptied even if a fresh turn entered the actor
    /// between `force_kill_turn_without_cancel_event` and this purge.
    ///
    /// #3029(D): when `clear_cancelled_active_anchor` is set (force purge),
    /// also release the active-turn anchor (`cancel_token` /
    /// `active_request_owner` / `active_user_message_id` / `turn_started_at` /
    /// `turn_started_instant`)
    /// — but ONLY if that anchor's token is already `cancelled`. The force
    /// path cancels the token via `cancel_active_token` before purging, so the
    /// just-killed turn's anchor is cleared, while a fresh *uncancelled* turn
    /// that entered the actor between force-kill and purge keeps its anchor
    /// (preserving the #2706 no-collateral-cancel guarantee).
    PurgeQueue {
        persistence: QueuePersistenceContext,
        clear_cancelled_active_anchor: bool,
        reply: oneshot::Sender<PurgeQueueResult>,
    },
    /// The forced Herdr cancel's purge, refused unless the queue is still the one it captured.
    #[cfg(unix)]
    PurgeQueueIfUnchanged(checked_purge::CheckedPurgeRequest),
    RestartDrain {
        persistence: QueuePersistenceContext,
        reply: oneshot::Sender<RestartDrainResult>,
    },
    #[cfg(any(test, feature = "test-support"))]
    TurnFixture(test_support::TurnFixture),
    #[cfg(any(test, feature = "test-support"))]
    AgeActiveTurnForTest {
        age: Duration,
        reply: oneshot::Sender<()>,
    },
    CloseIfIdle {
        purge: Box<registry_purge::IdlePurge>,
        reply: oneshot::Sender<registry_purge::MailboxPurgeOutcome>,
    },
    Injection(queued_head::HeadMsg),
}

/// #3167 — priority class of the mailbox active-turn slot. Lets the external-input
/// dequeue distinguish a low-priority background relay (monitor terminal-output
/// relay, self-paced TUI loop) from a real user/agent turn, so a queued external
/// USER intervention is not perpetually deferred behind a continuously-cycling
/// background turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActiveTurnKind {
    #[default]
    UserOrAgent,
    Background,
    MonitorAutoTurn,
}
impl ActiveTurnKind {
    pub fn is_background(self) -> bool {
        matches!(
            self,
            ActiveTurnKind::Background | ActiveTurnKind::MonitorAutoTurn
        )
    }
}

#[derive(Default)]
struct ChannelMailboxState {
    cancel_token: Option<Arc<CancelToken>>,
    active_request_owner: Option<UserId>,
    active_user_message_id: Option<MessageId>,
    active_turn_nonce: Option<String>,
    /// #3167 — priority class of the active-turn slot. `UserOrAgent` (default)
    /// for a real user/agent turn; background variants cover monitor
    /// terminal-output relay or self-paced TUI loop turns. Reset to default
    /// wherever the active-turn anchor is cleared.
    active_turn_kind: ActiveTurnKind,
    active_absorbed_source_ids: Vec<MessageId>,
    claim_log: claim_observation::ClaimLog,
    last_persistence: Option<QueuePersistenceContext>,
    recovery_started_at: Option<Instant>,
    /// #3297 r2 — purge tombstone set by `CloseIfIdle`; see `registry_purge.rs`.
    closed: bool,
    /// #1031: see `ChannelMailboxSnapshot::turn_started_at`. Mirrors the
    /// `cancel_token.is_some()` lifetime so the idle-detector freshness
    /// anchor is always source-of-truth from the mailbox actor itself.
    turn_started_at: Option<DateTime<Utc>>,
    /// Monotonic companion to `turn_started_at`, for in-process race guards
    /// that must distinguish a stale active claim from a fresh same-id claim.
    turn_started_instant: Option<Instant>,
    /// Which persisted episode a recovery re-mint may still re-open.
    remint_fence: remint_fence::FenceCell,
    queued_head: queued_head::HeadLedger,
}

impl ChannelMailboxState {
    fn injected_owns(
        &self,
        persistence: Option<&QueuePersistenceContext>,
        message: MessageId,
    ) -> bool {
        let provider = persistence
            .or(self.last_persistence.as_ref())
            .map(|context| &context.provider);
        crate::services::tui_prompt_dedupe::terminal_sources::terminal(
            provider,
            message,
            Instant::now(),
        )
        .is_some()
    }

    pub(super) fn record_claim(&mut self) {
        let mut ids: Vec<MessageId> = self.active_user_message_id.into_iter().collect();
        ids.extend(self.active_absorbed_source_ids.iter().copied());
        self.claim_log.record(ids);
    }
}

impl ChannelMailboxState {
    fn cancel_active(&self, target: CancelTarget, reason: String) -> CancelActiveTurnResult {
        let token = match target {
            CancelTarget::Active => self.cancel_token.clone(),
            CancelTarget::Current(expected) => matching_cancel_token(self, &expected),
            CancelTarget::HerdrStop(expected) => {
                return herdr_user_stop::herdr_user_stop_intent(
                    matching_cancel_token(self, &expected),
                    &reason,
                );
            }
            #[cfg(any(test, feature = "test-support"))]
            CancelTarget::Message(message) => self
                .cancel_token
                .clone()
                .filter(|_| self.active_user_message_id == Some(message)),
        };
        let already_stopping = token
            .as_ref()
            .is_some_and(|token| token.cancelled.load(std::sync::atomic::Ordering::Relaxed));
        if let Some(token) = &token
            && !already_stopping
        {
            token.publish_cancel(reason);
        }
        CancelActiveTurnResult {
            token,
            already_stopping,
        }
    }

    fn active_cancelled(&self) -> bool {
        self.cancel_token
            .as_ref()
            .is_some_and(|token| token.cancelled.load(std::sync::atomic::Ordering::Relaxed))
    }

    fn finish_status(&self) -> FinishTurnResult {
        FinishTurnResult {
            has_pending: self.v2_len().is_some_and(|count| count > 0),
            mailbox_online: true,
            ..Default::default()
        }
    }
}

fn finalize_turn_state(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    persistence: Option<&QueuePersistenceContext>,
) -> FinishTurnResult {
    let removed_token = release_active_turn_anchor(
        state,
        channel_id,
        persistence.map(|context| &context.provider),
    );
    FinishTurnResult {
        removed_token,
        ..state.finish_status()
    }
}

#[cfg(test)]
mod turn_finished_signal_tests {
    use super::*;

    #[tokio::test]
    async fn turn_finished_latch_short_circuits_late_subscribers() {
        let registry = ChannelMailboxRegistry::default();
        let channel_id = ChannelId::new(242_411);
        let handle = registry.handle(channel_id);

        assert!(
            handle
                .try_start_turn(
                    Arc::new(CancelToken::new()),
                    UserId::new(24),
                    MessageId::new(2411),
                )
                .await
        );
        let finished = handle.hard_stop().await;
        assert!(finished.removed_token.is_some());

        let signal = registry.turn_finished(channel_id);
        tokio::time::timeout(std::time::Duration::from_millis(25), signal.wait())
            .await
            .expect("late subscriber should observe latched turn-finished signal");
    }

    #[tokio::test]
    async fn turn_finished_reset_unlatches_on_new_turn() {
        let registry = ChannelMailboxRegistry::default();
        let channel_id = ChannelId::new(242_412);
        let handle = registry.handle(channel_id);

        assert!(
            handle
                .try_start_turn(
                    Arc::new(CancelToken::new()),
                    UserId::new(24),
                    MessageId::new(2412),
                )
                .await
        );
        let _ = handle.hard_stop().await;
        let signal = registry.turn_finished(channel_id);
        tokio::time::timeout(std::time::Duration::from_millis(25), signal.wait())
            .await
            .expect("finished turn should latch signal");

        assert!(
            handle
                .try_start_turn(
                    Arc::new(CancelToken::new()),
                    UserId::new(24),
                    MessageId::new(2413),
                )
                .await
        );
        let still_waiting =
            tokio::time::timeout(std::time::Duration::from_millis(25), signal.wait()).await;
        assert!(
            still_waiting.is_err(),
            "new active turn should reset the previous finished latch"
        );

        let _ = handle.hard_stop().await;
        tokio::time::timeout(std::time::Duration::from_millis(250), signal.wait())
            .await
            .expect("fresh finish should wake reset waiter");
    }
}

fn spawn_channel_mailbox(
    channel_id: ChannelId,
    fence: remint_fence::FenceCell,
    recovery_done: Arc<RecoveryDoneSignal>,
) -> ChannelMailboxHandle {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let own_recovery_done = recovery_done.clone();
    let retirement = actor_lifetime::RetireOnDrop(recovery_done.clone());
    tokio::spawn(async move {
        let _retirement = retirement;
        let mut state = ChannelMailboxState::spawned(channel_id, fence);
        while let Some(msg) = rx.recv().await {
            state = input_mailbox_step(state, channel_id, msg, &own_recovery_done);
        }
    });
    ChannelMailboxHandle {
        sender: tx,
        recovery_done,
    }
}

fn purge_queue(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    persistence: QueuePersistenceContext,
    clear_cancelled_active_anchor: bool,
    reply: oneshot::Sender<PurgeQueueResult>,
) {
    let released = clear_cancelled_active_anchor && state.active_cancelled();
    let error = if state.queued_head.v2.is_some() {
        Some("checked owner purge required".to_string())
    } else {
        match read_channel_queue(&persistence.provider, &persistence.token_hash, channel_id) {
            Ok(None) if released => state.permit_ordinary_release().err(),
            Ok(None) => None,
            Ok(Some(_)) => Some("queue purge owner unavailable".to_string()),
            Err(error) => Some(error),
        }
    };
    if let Some(error) = error {
        tracing::warn!(%channel_id, %error, "mailbox purge refused");
        let _ = reply.send(PurgeQueueResult {
            queued_head_refused: true,
            own_files_removed: Some(0),
            queue_len_after: state.v2_len().unwrap_or_default(),
            ..Default::default()
        });
        return;
    }
    if released {
        release_active_turn_anchor(state, channel_id, Some(&persistence.provider));
        mark_turn_finished_signal_done(channel_id);
    }
    let _ = reply.send(PurgeQueueResult {
        cleared_active_anchor: released,
        own_files_removed: Some(0),
        queue_len_after: state.v2_len().unwrap_or_default(),
        ..Default::default()
    });
}

fn input_mailbox_step(
    mut state: ChannelMailboxState,
    channel_id: ChannelId,
    msg: ChannelMailboxMsg,
    own_recovery_done: &Arc<RecoveryDoneSignal>,
) -> ChannelMailboxState {
    // A tombstoned actor serves only reads (enum docs).
    let Some(msg) = registry_purge::gate_closed_arm(&state, channel_id, msg) else {
        return state;
    };
    let Some(msg) = queued_head::route_v2(&mut state, channel_id, msg) else {
        return state;
    };
    match msg {
        ChannelMailboxMsg::Snapshot { reply } => {
            let _ = reply.send(state.snapshot());
        }
        ChannelMailboxMsg::HasActiveTurn { reply } => {
            let _ = reply.send(state.cancel_token.is_some());
        }
        ChannelMailboxMsg::HasBlockingActiveTurn { reply } => {
            // #3167 — a background turn (monitor relay / TUI loop)
            // does not block dequeuing a queued user intervention.
            let _ =
                reply.send(state.cancel_token.is_some() && !state.active_turn_kind.is_background());
        }
        ChannelMailboxMsg::CancelToken { reply } => {
            let _ = reply.send(state.cancel_token.clone());
        }
        ChannelMailboxMsg::CancelActiveTurn {
            target,
            reason,
            reply,
        } => {
            let _ = reply.send(state.cancel_active(target, reason));
        }
        ChannelMailboxMsg::CancelActiveTurnIfCurrentUnlessHerdr {
            expected_token,
            reason,
            reply,
        } => {
            let token = matching_cancel_token(&state, &expected_token);
            let _ = reply.send(StopCancel::decide(token, reason));
        }
        ChannelMailboxMsg::CancelActiveBackgroundTurnIfCurrent { reply } => {
            let newly_cancelled = state.active_turn_kind.is_background() && {
                let result = state.cancel_active(
                    CancelTarget::Active,
                    "idle_queue_user_supersede_background".into(),
                );
                result.token.is_some() && !result.already_stopping
            };
            let _ = reply.send(newly_cancelled);
        }
        ChannelMailboxMsg::TryStartTurn {
            cancel_token,
            request_owner,
            user_message_id,
            turn_kind,
            admission_order,
            fence_episode,
            owner_front,
            persistence,
            reply,
        } => {
            // #3167 BLOCKER-2 / #5937 — a claim yields to work that was
            // queued or reserved before it; see `inbound_order`. A
            // claim that cannot start must disturb neither gate.
            let fence = &state.remint_fence;
            let refused_released_episode = fence_episode
                .is_some_and(|episode| fence.refuses(user_message_id, episode.as_deref()));
            let idle = state.cancel_token.is_none()
                && !refused_released_episode
                && !state.remint_fence.refuses_discarded(&[user_message_id]);
            let admission_order = if turn_kind.is_background() {
                TurnAdmissionOrder::BehindQueue
            } else {
                admission_order
            };
            let yields = idle
                && (queued_head::blocks_claims(
                    &mut state,
                    (channel_id, persistence.as_ref()),
                    (user_message_id.get(), admission_order, owner_front.as_ref()),
                ) || state.injected_owns(persistence.as_ref(), user_message_id));
            let can_start = idle && !yields;
            let _ = reply.send(TryStartTurnResult {
                refused_released_episode,
                started: if !can_start {
                    false
                } else {
                    reset_turn_finished_signal(channel_id);
                    state.active_turn_nonce = cancel_token.turn_nonce().map(str::to_owned);
                    state
                        .remint_fence
                        .note_started(Some(user_message_id), cancel_token.turn_nonce());
                    state.cancel_token = Some(cancel_token);
                    state.active_request_owner = Some(request_owner);
                    state.active_user_message_id = Some(user_message_id);
                    // #3167 — record the slot's priority class so the
                    // dequeue gates can treat a background turn as
                    // non-blocking.
                    state.active_turn_kind = turn_kind;
                    state.active_absorbed_source_ids.clear();
                    if let (Some(front), Some(owner)) =
                        (owner_front.as_ref(), state.queued_head.v2.as_ref())
                    {
                        for item in std::iter::once(front.1.clone()).chain(owner.followers()) {
                            for id in
                                std::iter::once(item.message_id).chain(item.source_message_ids)
                            {
                                let id = MessageId::new(id);
                                if id != user_message_id
                                    && !state.active_absorbed_source_ids.contains(&id)
                                {
                                    state.active_absorbed_source_ids.push(id);
                                }
                            }
                        }
                    }
                    if let Some(context) = persistence {
                        state.last_persistence = Some(context);
                    }
                    state.record_claim();
                    state.recovery_started_at = None;
                    state.turn_started_at = Some(Utc::now());
                    state.turn_started_instant = Some(Instant::now());
                    true
                },
                absorbed_source_ids: state.active_absorbed_source_ids.clone(),
                queue_exit_events: Vec::new(),
                persistence_error: None,
            });
        }
        ChannelMailboxMsg::RecoveryKickoff {
            cancel_token,
            request_owner,
            user_message_id,
            reply,
        } => {
            // CAS: a refused kickoff leaves the slot, its signals and the fence untouched.
            if let Some(refusal) = kickoff_refusal(&state, &cancel_token, user_message_id) {
                let _ = reply.send(refusal);
                return state;
            }
            own_recovery_done.reset();
            reset_turn_finished_signal(channel_id);
            let activated_turn = state.cancel_token.is_none();
            state.active_turn_nonce = cancel_token.turn_nonce().map(str::to_owned);
            state
                .remint_fence
                .note_kickoff(activated_turn, user_message_id, &cancel_token);
            state.cancel_token = Some(cancel_token);
            state.active_request_owner = Some(request_owner);
            state.active_user_message_id = user_message_id;
            // #3167 — a recovery turn is a real (non-background) turn.
            state.active_turn_kind = ActiveTurnKind::default();
            state.record_claim();
            let recovery_started_at = Instant::now();
            state.recovery_started_at = Some(recovery_started_at);
            state.turn_started_at = Some(Utc::now());
            state.turn_started_instant = Some(recovery_started_at);
            let _ = reply.send(RecoveryKickoffResult::Activated);
        }
        ChannelMailboxMsg::ClearRecoveryMarker { reply } => {
            state.recovery_started_at = None;
            let _ = reply.send(());
        }
        ChannelMailboxMsg::HasPendingSoftQueue { persistence, reply } => {
            let result =
                read_channel_queue(&persistence.provider, &persistence.token_hash, channel_id);
            let (has_pending, persistence_error) = match result {
                Ok(None) => (false, None),
                Ok(Some(snapshot)) if !snapshot.holds_input() => (false, None),
                Ok(Some(_)) => (true, Some("queue owner unavailable".into())),
                Err(error) => (true, Some(error)),
            };
            let _ = reply.send(HasPendingSoftQueueResult {
                has_pending,
                persistence_error,
                queue_exit_events: Vec::new(),
            });
        }
        ChannelMailboxMsg::CancelQueuedPrimaryMessage {
            persistence, reply, ..
        } => {
            let persistence_error = match read_channel_queue(
                &persistence.provider,
                &persistence.token_hash,
                channel_id,
            ) {
                Ok(None) => None,
                Ok(Some(snapshot)) if !snapshot.holds_input() => None,
                Ok(Some(_)) => Some("queue owner unavailable".into()),
                Err(error) => Some(error),
            };
            let _ = reply.send(CancelQueuedMessageResult {
                persistence_error,
                ..Default::default()
            });
        }
        ChannelMailboxMsg::FinishTurn { persistence, reply } => {
            episode_identity::finish_turn(&mut state, channel_id, Some(persistence), reply);
        }
        ChannelMailboxMsg::FinishTurnIfToken {
            expected,
            persistence,
            reply,
        } => {
            let finish = episode_identity::finish_turn_if_token;
            finish(&mut state, channel_id, expected, persistence, reply);
        }
        ChannelMailboxMsg::FinishTurnIfMatches { request, reply } => {
            episode_identity::finish_turn_if_matches(&mut state, channel_id, *request, reply);
        }
        #[cfg(any(test, feature = "test-support"))]
        ChannelMailboxMsg::HardStop { reply } => {
            let persistence = state.last_persistence.clone();
            let _ = reply.send(finalize_turn_state(
                &mut state,
                channel_id,
                persistence.as_ref(),
            ));
            mark_turn_finished_signal_done(channel_id);
        }
        ChannelMailboxMsg::FinishCancelledTurn { reply } => {
            episode_identity::finish_turn(&mut state, channel_id, None, reply);
        }
        ChannelMailboxMsg::Clear {
            persistence,
            active,
            reply,
        } => {
            let _ = reply.send(clear_channel::clear_and_signal(
                &mut state,
                channel_id,
                persistence,
                active,
            ));
        }
        ChannelMailboxMsg::PurgeQueue {
            persistence,
            clear_cancelled_active_anchor,
            reply,
        } => {
            purge_queue(
                &mut state,
                channel_id,
                persistence,
                clear_cancelled_active_anchor,
                reply,
            );
        }
        #[cfg(unix)]
        ChannelMailboxMsg::PurgeQueueIfUnchanged(request) => request.run(&mut state, channel_id),
        ChannelMailboxMsg::RestartDrain { persistence, reply } => {
            let persistence_error =
                read_channel_queue(&persistence.provider, &persistence.token_hash, channel_id)
                    .err();
            let _ = reply.send(RestartDrainResult {
                queued_count: 0,
                persistence_error,
            });
        }
        #[cfg(any(test, feature = "test-support"))]
        ChannelMailboxMsg::TurnFixture(fixture) => fixture.apply(&mut state, channel_id),
        #[cfg(any(test, feature = "test-support"))]
        ChannelMailboxMsg::AgeActiveTurnForTest { age, reply } => {
            if state.cancel_token.is_some() {
                let wall_age = chrono::Duration::from_std(age)
                    .expect("active-turn test age must fit chrono duration");
                state.turn_started_at = Some(Utc::now() - wall_age);
                state.turn_started_instant = Instant::now()
                    .checked_sub(age)
                    .or(state.turn_started_instant);
            }
            let _ = reply.send(());
        }
        msg @ ChannelMailboxMsg::CloseIfIdle { .. } => {
            registry_purge::answer_close_if_idle(&mut state, channel_id, msg)
        }
        ChannelMailboxMsg::Injection(msg) => queued_head::step(&mut state, channel_id, msg),
    }
    state
}

// #3167 BLOCKER-3 — a SINGLE process-wide lock shared by EVERY test in this
// file that mutates (or depends on) the process-global `AGENTDESK_ROOT_DIR`
// env (the durable-queue persistence root). Previously each test module
// declared its OWN `static TEST_ENV_LOCK`; separate Mutex instances do NOT
// serialize across modules, so under the default parallel `cargo test --lib`
// an env-mutating test in module A could clobber the root that an env-reading
// test in module B (e.g. `purge_queue_tests`) relied on → spurious failures.
// All env-touching test modules below now share THIS one lock, so any two such
// tests are mutually exclusive regardless of which module they live in.
#[cfg(any(test, feature = "test-support"))]
#[path = "turn_orchestrator/test_support_tests.rs"]
pub mod test_support;

#[cfg(test)]
mod guarded_finish_cutoff_tests {
    use super::*;

    #[tokio::test]
    async fn sweep_start_cutoff_preserves_fresh_same_id_turn() {
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(ChannelId::new(4_573_001));
        let user_msg_id = MessageId::new(9_101);
        let sweep_started_before = Instant::now();
        let fresh_token = Arc::new(CancelToken::new());

        assert!(
            handle
                .try_start_turn(fresh_token.clone(), UserId::new(7), user_msg_id)
                .await
        );
        let result = handle
            .finish_turn_if_matches_started_before(
                user_msg_id,
                sweep_started_before,
                QueuePersistenceContext::new(
                    &ProviderKind::Claude,
                    "sweeper-start-cutoff-test",
                    None,
                ),
            )
            .await;

        assert!(result.removed_token.is_none());
        let snapshot = handle.snapshot().await;
        assert_eq!(snapshot.active_user_message_id, Some(user_msg_id));
        assert!(
            snapshot
                .cancel_token
                .as_ref()
                .is_some_and(|token| Arc::ptr_eq(token, &fresh_token))
        );
    }
}

#[cfg(test)]
mod actor_hydrate_regression_tests {
    use super::*;
    use std::sync::atomic::Ordering;
    use std::time::SystemTime;

    #[tokio::test]
    async fn cancel_active_turn_if_current_ignores_stale_watchdog_token() {
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(ChannelId::new(46));
        let active_token = Arc::new(CancelToken::new());
        let stale_token = Arc::new(CancelToken::new());

        handle
            .try_start_turn(active_token.clone(), UserId::new(9), MessageId::new(91))
            .await;

        let stale = handle
            .cancel_active_turn_if_current_with_reason(stale_token, "stale watchdog".into())
            .await;
        assert!(stale.token.is_none());
        assert!(!stale.already_stopping);
        assert!(
            !active_token
                .cancelled
                .load(std::sync::atomic::Ordering::Relaxed)
        );

        let current = handle
            .cancel_active_turn_if_current_with_reason(active_token.clone(), "watchdog".into())
            .await;
        assert!(current.token.is_some());
        assert_eq!(active_token.cancel_source().as_deref(), Some("watchdog"));
        assert!(!current.already_stopping);
        assert!(
            active_token
                .cancelled
                .load(std::sync::atomic::Ordering::Relaxed)
        );
    }

    #[test]
    fn cleanup_stale_pending_queue_tmp_files_removes_only_stale_tmp_artifacts() {
        let tmp = tempfile::tempdir().unwrap();
        let provider = ProviderKind::Claude;
        let token_hash = "tmp-cleanup-direct";
        let stale_tmp_a = tmp.path().join(".12345.json.interrupted.tmp");
        let stale_tmp_b = tmp.path().join(".23456.json.interrupted.tmp");
        let queue_json = tmp.path().join("34567.json");
        std::fs::write(&stale_tmp_a, b"partial").unwrap();
        std::fs::write(&stale_tmp_b, b"partial").unwrap();
        std::fs::write(&queue_json, b"[]").unwrap();

        let audits = cleanup_stale_pending_queue_tmp_files_in_dir(
            &provider,
            token_hash,
            tmp.path(),
            SystemTime::now() + Duration::from_secs(120),
            Duration::from_secs(60),
        );

        assert_eq!(audits.len(), 2);
        assert!(
            audits.iter().any(|audit| {
                audit.channel_id == Some(12345) && audit.action == "removed_stale"
            })
        );
        assert!(
            audits.iter().any(|audit| {
                audit.channel_id == Some(23456) && audit.action == "removed_stale"
            })
        );
        assert!(!stale_tmp_a.exists());
        assert!(!stale_tmp_b.exists());
        assert!(
            queue_json.exists(),
            "cleanup must not touch real queue files"
        );
    }

    #[test]
    fn cleanup_stale_pending_queue_tmp_files_preserves_active_tmp_writes() {
        let tmp = tempfile::tempdir().unwrap();
        let provider = ProviderKind::Claude;
        let token_hash = "tmp-cleanup-active";
        let active_tmp = tmp.path().join(".45678.json.inflight.tmp");
        std::fs::write(&active_tmp, b"partial").unwrap();

        let audits = cleanup_stale_pending_queue_tmp_files_in_dir(
            &provider,
            token_hash,
            tmp.path(),
            SystemTime::now(),
            Duration::from_secs(60),
        );

        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].channel_id, Some(45678));
        assert_eq!(audits[0].action, "preserved_active");
        assert!(active_tmp.exists(), "fresh tmp writes must be preserved");
    }

    #[test]
    fn cleanup_stale_pending_queue_tmp_files_under_root_scans_all_token_dirs() {
        let root = tempfile::tempdir().unwrap();
        let claude_token_dir = root.path().join("claude").join("token-a");
        let codex_token_dir = root.path().join("codex").join("token-b");
        std::fs::create_dir_all(&claude_token_dir).unwrap();
        std::fs::create_dir_all(&codex_token_dir).unwrap();

        let stale_tmp = claude_token_dir.join(".11111.json.interrupted.tmp");
        let stale_tmp_other_provider = codex_token_dir.join(".22222.json.inflight.tmp");
        let queue_json = claude_token_dir.join("33333.json");
        let out_of_scope_tmp = root.path().join(".44444.json.interrupted.tmp");
        std::fs::write(&stale_tmp, b"partial").unwrap();
        std::fs::write(&stale_tmp_other_provider, b"partial").unwrap();
        std::fs::write(&queue_json, b"[]").unwrap();
        std::fs::write(&out_of_scope_tmp, b"partial").unwrap();

        let audits = cleanup_stale_pending_queue_tmp_files_under_root(
            root.path(),
            SystemTime::now() + Duration::from_secs(120),
            Duration::from_secs(60),
        );

        assert_eq!(audits.len(), 2);
        assert!(
            audits.iter().any(|audit| {
                audit.channel_id == Some(11111) && audit.action == "removed_stale"
            }),
            "stale tmp files in token directories should be removed"
        );
        assert!(
            audits.iter().any(|audit| {
                audit.channel_id == Some(22222) && audit.action == "removed_stale"
            }),
            "old tmp files for every provider/token should be checked"
        );
        assert!(!stale_tmp.exists());
        assert!(!stale_tmp_other_provider.exists());
        assert!(queue_json.exists(), "real queue files must be preserved");
        assert!(
            out_of_scope_tmp.exists(),
            "root-level tmp files are not pending queue token snapshots"
        );
    }

    /// #2374 — the mailbox actor must own the reason-write so that the
    /// reason and the `cancelled` flip happen as one serialized
    /// transition per channel. Verifies: after a single
    /// `cancel_active_turn_with_reason` round trip, the returned token
    /// is cancelled AND carries the supplied label.
    #[tokio::test]
    async fn cancel_active_turn_with_reason_writes_label_and_flips_atomically() {
        let channel_id = ChannelId::new(2374001);
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(channel_id);

        let cancel_token = Arc::new(CancelToken::new());
        let started = handle
            .try_start_turn(cancel_token.clone(), UserId::new(1), MessageId::new(11))
            .await;
        assert!(started, "fresh channel must accept the new turn");

        let result = handle
            .cancel_active_turn_with_reason("voice_foreground_cancel_during_handoff".to_string())
            .await;

        let returned = result.token.expect("cancel returned the active token");
        assert!(
            returned.cancelled.load(Ordering::Relaxed),
            "actor must flip `cancelled` as part of the reason-owned transition"
        );
        assert_eq!(
            returned.cancel_source().as_deref(),
            Some("voice_foreground_cancel_during_handoff"),
            "actor must write the reason label inside the same actor step \
             (not from the caller task)"
        );
        assert!(
            !result.already_stopping,
            "first cancel must not report already_stopping"
        );
    }

    #[tokio::test]
    async fn concurrent_cancels_do_not_trample_each_others_reason() {
        let channel_id = ChannelId::new(2374002);
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(channel_id);

        let cancel_token = Arc::new(CancelToken::new());
        handle
            .try_start_turn(cancel_token.clone(), UserId::new(1), MessageId::new(22))
            .await;

        // Fire two concurrent cancel attempts with different reasons.
        // Whichever the actor dequeues first must win the attribution;
        // the loser must observe `already_stopping=true` AND find the
        // recorded reason unchanged.
        let handle_a = handle.clone();
        let handle_b = handle.clone();
        let task_a = tokio::spawn(async move {
            handle_a
                .cancel_active_turn_with_reason("operator_stop_live_cut".to_string())
                .await
        });
        let task_b = tokio::spawn(async move {
            handle_b
                .cancel_active_turn_with_reason("watchdog_timeout".to_string())
                .await
        });
        let res_a = task_a.await.expect("task a panicked");
        let res_b = task_b.await.expect("task b panicked");

        // Exactly one of the two cancellers must observe
        // `already_stopping=false` (the winner). The other must observe
        // `already_stopping=true` (the loser).
        let winner_count = [&res_a, &res_b]
            .iter()
            .filter(|r| !r.already_stopping)
            .count();
        assert_eq!(
            winner_count, 1,
            "exactly one canceller can win the actor's serialized flip"
        );

        // The winner's reason must be the one persisted. Since the
        // actor is the sole writer, the winner's label is whichever
        // task the actor dequeued first; the loser's later message
        // must NOT mutate the label.
        let winner_label = if !res_a.already_stopping {
            "operator_stop_live_cut"
        } else {
            "watchdog_timeout"
        };
        assert_eq!(
            cancel_token.cancel_source().as_deref(),
            Some(winner_label),
            "loser's reason must NOT overwrite the winner's (actor-owned write)"
        );
        assert!(
            cancel_token.cancelled.load(Ordering::Relaxed),
            "token must be cancelled after either cancel returns"
        );
    }

    /// #2374 — `cancel_active_turn_if_current_with_reason` keeps the
    /// stale-caller guard. A token that no longer matches the active
    /// turn must NOT flip `cancelled` on the live turn nor write a
    /// reason.
    #[tokio::test]
    async fn cancel_if_current_with_reason_rejects_stale_token() {
        let channel_id = ChannelId::new(2374003);
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(channel_id);

        let stale_token = Arc::new(CancelToken::new());
        let live_token = Arc::new(CancelToken::new());
        handle
            .try_start_turn(live_token.clone(), UserId::new(1), MessageId::new(33))
            .await;

        let result = handle
            .cancel_active_turn_if_current_with_reason(
                stale_token.clone(),
                "stale_caller_reason".to_string(),
            )
            .await;

        assert!(
            result.token.is_none(),
            "stale `if_current` caller must not match the live turn"
        );
        assert!(
            !live_token.cancelled.load(Ordering::Relaxed),
            "live turn must NOT be cancelled by a stale caller"
        );
        assert!(
            live_token.cancel_source().is_none(),
            "live turn must NOT carry the stale caller's reason"
        );
    }

    /// A Herdr user stop is admitted once, only for the current token, and never cancels it;
    /// without settlement or Herdr state nothing is admitted, and the legacy arm is unchanged.
    #[cfg(unix)]
    #[tokio::test]
    async fn herdr_user_stop_records_one_intent_and_never_cancels() {
        use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
        use crate::services::provider::cancel_token_claude_interrupt::HERDR_SETTLEMENT_OVERRIDE;
        let registry = ChannelMailboxRegistry::default();
        let owner = |channel: u64| HostedOwner {
            provider: "codex".into(),
            discord_token_hash: "hash".into(),
            channel_id: channel.to_string(),
            logical_key: format!("AgentDesk-codex-intent-{channel}"),
            owner_node: "node".into(),
            runtime_root: "/tmp".into(),
        };
        let handle = registry.handle(ChannelId::new(5_340_320_001));
        let (stale, live) = (Arc::new(CancelToken::new()), Arc::new(CancelToken::new()));
        let intent = live.prepare_herdr_interrupt(ProviderKind::Codex, &owner(5_340_320_001));
        stale.prepare_herdr_interrupt(ProviderKind::Codex, &owner(5_340_320_001));
        handle
            .try_start_turn(live.clone(), UserId::new(1), MessageId::new(33))
            .await;

        HERDR_SETTLEMENT_OVERRIDE.set(false);
        let unsettled = handle
            .admit_herdr_user_stop_if_current(live.clone(), "/stop".into())
            .await;
        HERDR_SETTLEMENT_OVERRIDE.set(true);
        assert!(unsettled.token.is_none(), "no settlement admits nothing");
        assert!(!intent.user_stop.load(Ordering::Acquire));

        let stale_stop = handle
            .admit_herdr_user_stop_if_current(stale.clone(), "/stop".into())
            .await;
        assert!(stale_stop.token.is_none(), "a stale token admits nothing");
        let stale_intent = stale.herdr_interrupt_state().unwrap();
        assert!(!stale_intent.user_stop.load(Ordering::Acquire));

        let first = handle
            .admit_herdr_user_stop_if_current(live.clone(), "/stop".into())
            .await;
        assert!(first.token.is_some() && !first.already_stopping);
        assert!(intent.user_stop.load(Ordering::Acquire));
        let second = handle
            .admit_herdr_user_stop_if_current(live.clone(), "!stop".into())
            .await;
        assert!(second.token.is_some() && second.already_stopping);
        assert!(
            !live.cancelled.load(Ordering::Acquire),
            "the token is never cancelled"
        );
        assert!(live.cancel_source().is_none());
        let snapshot = handle.snapshot().await;
        assert!(Arc::ptr_eq(snapshot.cancel_token.as_ref().unwrap(), &live));

        let plain = Arc::new(CancelToken::new());
        let other = registry.handle(ChannelId::new(5_340_320_002));
        other
            .try_start_turn(plain.clone(), UserId::new(1), MessageId::new(34))
            .await;
        let refused = other
            .admit_herdr_user_stop_if_current(plain.clone(), "/stop".into())
            .await;
        assert!(refused.token.is_none() && !plain.cancelled.load(Ordering::Acquire));
        let legacy = other
            .cancel_active_turn_if_current_with_reason(plain.clone(), "legacy".into())
            .await;
        assert!(legacy.token.is_some() && !legacy.already_stopping);
        assert!(plain.cancelled.load(Ordering::Acquire));
    }

    /// #2374 Codex round-1 fix (HIGH-1) —
    /// `cancel_active_turn_if_user_message_with_reason` MUST cancel
    /// only when the active turn's `user_message_id` matches.
    #[tokio::test]
    async fn cancel_if_user_message_matches_cancels_with_reason() {
        let channel_id = ChannelId::new(2374004);
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(channel_id);

        let live_token = Arc::new(CancelToken::new());
        let handoff_msg = MessageId::new(987_654);
        handle
            .try_start_turn(live_token.clone(), UserId::new(1), handoff_msg)
            .await;

        let result = handle
            .cancel_active_turn_if_user_message_with_reason(
                handoff_msg,
                "voice_foreground_cancel_during_handoff".to_string(),
            )
            .await;

        assert!(
            result.token.is_some(),
            "matching user_message_id must cancel the active turn"
        );
        assert!(live_token.cancelled.load(Ordering::Relaxed));
        assert_eq!(
            live_token.cancel_source().as_deref(),
            Some("voice_foreground_cancel_during_handoff"),
        );
    }

    /// #2374 Codex round-1 fix (HIGH-1) — identity-guarded cancel MUST
    /// NOT touch the live turn when the active `user_message_id`
    /// belongs to a DIFFERENT message id than the caller's expected
    /// handoff id. This is the exact scenario the original PR missed:
    /// a tombstone retry arriving after the original handoff turn
    /// finalized and an unrelated turn started on the same target
    /// channel.
    #[tokio::test]
    async fn cancel_if_user_message_rejects_unrelated_active_turn() {
        let channel_id = ChannelId::new(2374005);
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(channel_id);

        // Active turn is an UNRELATED message (e.g. the original
        // handoff turn finalized and a new turn started).
        let live_token = Arc::new(CancelToken::new());
        let unrelated_msg = MessageId::new(111_111);
        let handoff_msg = MessageId::new(999_999);
        handle
            .try_start_turn(live_token.clone(), UserId::new(1), unrelated_msg)
            .await;

        let result = handle
            .cancel_active_turn_if_user_message_with_reason(
                handoff_msg,
                "voice_foreground_cancel_during_handoff".to_string(),
            )
            .await;

        assert!(
            result.token.is_none(),
            "identity-guarded cancel must NOT match an unrelated active turn"
        );
        assert!(
            !live_token.cancelled.load(Ordering::Relaxed),
            "unrelated active turn must NOT be cancelled by a tombstone retry"
        );
        assert!(
            live_token.cancel_source().is_none(),
            "unrelated active turn must NOT carry the handoff reason"
        );
    }

    /// #2374 Codex round-1 fix (HIGH-1) — identity-guarded cancel
    /// returns `None` when no active turn exists. This is the
    /// "handoff turn already finalized" case: the tombstone retry
    /// must observe no live token AND not affect any future turn.
    #[tokio::test]
    async fn cancel_if_user_message_returns_none_when_no_active_turn() {
        let channel_id = ChannelId::new(2374006);
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(channel_id);

        let result = handle
            .cancel_active_turn_if_user_message_with_reason(
                MessageId::new(42),
                "voice_foreground_cancel_during_handoff".to_string(),
            )
            .await;

        assert!(
            result.token.is_none(),
            "no-active-turn case must return None — no work to cancel"
        );
        assert!(
            !result.already_stopping,
            "no-active-turn case must not report already_stopping"
        );
    }
}

// #3167 — the active-turn priority class lets the external-input dequeue treat
// a low-priority background relay (monitor terminal-output relay / self-paced
// TUI loop) as non-blocking, so a queued external USER intervention is not
// starved behind a continuously-cycling background turn.
#[cfg(test)]
mod active_turn_kind_tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[test]
    fn background_start_yields_to_queued_backlog() {
        use queued_head::root_test_support::{ctx, human, root, run};
        let _root = root();
        run(async {
            let registry = ChannelMailboxRegistry::default();
            let start = |handle: &ChannelMailboxHandle, id, kind| {
                handle.try_start_turn_kinded_with_persistence(
                    Arc::new(CancelToken::new()),
                    UserId::new(1),
                    MessageId::new(id),
                    kind,
                    TurnAdmissionOrder::Immediate,
                    ctx(),
                )
            };
            let empty = registry.handle(ChannelId::new(3_167_201));
            assert!(start(&empty, 11, ActiveTurnKind::Background).await.started);
            let channel = ChannelId::new(3_167_202);
            let backlog = registry.handle(channel);
            test_support::admit_v2_fixture(&backlog, channel, human(101, 7, "queued"), &ctx())
                .await
                .unwrap();
            assert!(
                !start(&backlog, 22, ActiveTurnKind::Background)
                    .await
                    .started
            );
            assert!(!backlog.has_active_turn().await.unwrap());
            assert!(
                start(&backlog, 33, ActiveTurnKind::UserOrAgent)
                    .await
                    .started
            );
            assert_eq!(backlog.try_snapshot().await.unwrap().queue_depth(), 1);
        });
    }

    #[test]
    fn background_yields_during_dequeue_to_claim_window() {
        use queued_head::root_test_support::{ctx, human, root, run};
        let _root = root();
        run(async {
            let channel = ChannelId::new(3_167_211);
            let handle = ChannelMailboxRegistry::default().handle(channel);
            test_support::admit_v2_fixture(&handle, channel, human(102, 7, "queued"), &ctx())
                .await
                .unwrap();
            let front = handle
                .v2_request(|slot| {
                    let owner = slot.as_mut().unwrap();
                    let front = owner.front().unwrap();
                    assert!(owner.grant_front(&front)?);
                    Ok(front)
                })
                .await
                .unwrap();
            let refused = handle
                .try_start_turn_kinded_with_persistence(
                    Arc::new(CancelToken::new()),
                    UserId::new(1),
                    MessageId::new(23),
                    ActiveTurnKind::Background,
                    TurnAdmissionOrder::Immediate,
                    ctx(),
                )
                .await;
            assert!(!refused.started);
            assert!(!handle.has_active_turn().await.unwrap());
            let claimed = handle
                .v2_request(move |slot| {
                    let owner = slot.as_mut().unwrap();
                    owner
                        .claim_turn(front.1.message_id, &front)
                        .ok_or("grant was lost".into())
                })
                .await
                .unwrap();
            assert!(
                handle
                    .try_start_owner_front(
                        (Arc::new(CancelToken::new()), UserId::new(7)),
                        claimed,
                        ctx()
                    )
                    .await
                    .started
            );
            assert_eq!(
                handle.try_snapshot().await.unwrap().active_user_message_id,
                Some(MessageId::new(102))
            );
        });
    }

    #[test]
    fn queued_user_message_survives_loop_injection_preemption() {
        use queued_head::root_test_support::{ctx, human, root, run};
        let _root = root();
        run(async {
            let channel = ChannelId::new(3_903_100);
            let handle = ChannelMailboxRegistry::default().handle(channel);
            assert!(
                handle
                    .try_start_turn_kinded_with_persistence(
                        Arc::new(CancelToken::new()),
                        UserId::new(1),
                        MessageId::new(7_001),
                        ActiveTurnKind::Background,
                        TurnAdmissionOrder::Immediate,
                        ctx()
                    )
                    .await
                    .started
            );
            test_support::admit_v2_fixture(&handle, channel, human(7_100, 7, "user"), &ctx())
                .await
                .unwrap();
            assert!(handle.has_active_turn().await.unwrap());
            assert!(!handle.has_blocking_active_turn().await.unwrap());
            assert!(handle.cancel_active_background_turn_if_current().await);
            assert!(handle.finish_turn(ctx()).await.has_pending);
            assert!(!handle.has_active_turn().await.unwrap());
            let claimed = handle
                .v2_request(|slot| {
                    let owner = slot.as_mut().unwrap();
                    let front = owner.front().unwrap();
                    assert_eq!(front.1.message_id, 7_100);
                    assert!(owner.grant_front(&front)?);
                    owner
                        .claim_turn(front.1.message_id, &front)
                        .ok_or("grant was lost".into())
                })
                .await
                .unwrap();
            assert!(
                handle
                    .try_start_owner_front(
                        (Arc::new(CancelToken::new()), UserId::new(7)),
                        claimed.clone(),
                        ctx()
                    )
                    .await
                    .started
            );
            handle
                .v2_request(move |slot| {
                    let owner = slot.as_mut().unwrap();
                    let number = owner.claim_number();
                    owner
                        .complete_claimed_locally((&claimed, number), 0)
                        .map_err(String::from)?;
                    assert!(owner.front().is_none());
                    assert!(owner.snapshot.items.is_empty());
                    assert!(
                        owner
                            .complete_claimed_locally((&claimed, number), 0)
                            .is_err()
                    );
                    Ok(())
                })
                .await
                .unwrap();
            assert!(!handle.finish_turn(ctx()).await.has_pending);
            assert_eq!(handle.try_snapshot().await.unwrap().queue_depth(), 0);
        });
    }

    #[tokio::test]
    async fn background_turn_is_active_but_not_blocking() {
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(ChannelId::new(3_167_001));

        assert!(
            handle
                .try_start_turn_kinded(
                    Arc::new(CancelToken::new()),
                    UserId::new(1),
                    MessageId::new(11),
                    ActiveTurnKind::Background,
                )
                .await
        );

        assert!(
            handle.has_active_turn().await.unwrap(),
            "a background turn still holds the slot for `has_active_turn`"
        );
        assert!(
            !handle.has_blocking_active_turn().await.unwrap(),
            "#3167: a background turn must NOT block a queued user intervention"
        );
        assert_eq!(
            handle.try_snapshot().await.unwrap().active_turn_kind,
            ActiveTurnKind::Background,
        );
    }

    #[tokio::test]
    async fn user_turn_is_blocking() {
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(ChannelId::new(3_167_002));

        assert!(
            handle
                .try_start_turn(
                    Arc::new(CancelToken::new()),
                    UserId::new(2),
                    MessageId::new(22),
                )
                .await
        );

        assert!(handle.has_active_turn().await.unwrap());
        assert!(
            handle.has_blocking_active_turn().await.unwrap(),
            "a real user/agent turn must block the dequeue"
        );
        assert_eq!(
            handle.try_snapshot().await.unwrap().active_turn_kind,
            ActiveTurnKind::UserOrAgent,
        );
    }

    #[tokio::test]
    async fn finalize_clears_kind() {
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(ChannelId::new(3_167_003));

        assert!(
            handle
                .try_start_turn_kinded(
                    Arc::new(CancelToken::new()),
                    UserId::new(3),
                    MessageId::new(33),
                    ActiveTurnKind::Background,
                )
                .await
        );
        assert_eq!(
            handle.try_snapshot().await.unwrap().active_turn_kind,
            ActiveTurnKind::Background,
        );

        let _ = handle.hard_stop().await;

        assert!(!handle.has_active_turn().await.unwrap());
        let idle = handle.try_snapshot().await.unwrap();
        assert!(idle.cancel_token.is_none());
        assert_eq!(idle.active_turn_kind, ActiveTurnKind::default());

        // A fresh default turn after a background finalize is UserOrAgent, not
        // a leaked Background.
        assert!(
            handle
                .try_start_turn(
                    Arc::new(CancelToken::new()),
                    UserId::new(3),
                    MessageId::new(34),
                )
                .await
        );
        assert_eq!(
            handle.try_snapshot().await.unwrap().active_turn_kind,
            ActiveTurnKind::UserOrAgent,
            "the kind must not leak from the previous background turn"
        );
    }

    #[tokio::test]
    async fn restore_preserves_kind() {
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(ChannelId::new(3_167_004));

        let owner = UserId::new(4);
        let message = MessageId::new(44);
        let first = Arc::new(CancelToken::new());
        let next = Arc::new(CancelToken::new());
        let kind = ActiveTurnKind::Background;
        assert!(
            handle
                .try_start_turn(first.clone(), UserId::new(3), MessageId::new(33))
                .await
        );
        let before = handle.try_snapshot().await.unwrap();
        let kickoff = handle
            .recovery_kickoff(next.clone(), owner, Some(message))
            .await;
        assert_eq!(kickoff, RecoveryKickoffResult::OccupiedDifferentEpisode);
        let occupant = handle.cancel_token().await.unwrap().unwrap();
        assert!(Arc::ptr_eq(&occupant, &first));

        handle
            .restore_active_turn_kinded(next.clone(), owner, message, kind)
            .await;
        let restored = handle.try_snapshot().await.unwrap();
        assert!(Arc::ptr_eq(&restored.cancel_token.unwrap(), &next));
        assert_eq!(restored.active_request_owner, Some(owner));
        assert_eq!(restored.active_user_message_id, Some(message));
        assert_eq!(restored.active_turn_nonce.as_deref(), next.turn_nonce());
        assert_eq!(restored.turn_started_at, before.turn_started_at);
        assert_eq!(restored.active_turn_kind, kind);
        assert!(handle.has_active_turn().await.unwrap());
        assert!(
            !handle.has_blocking_active_turn().await.unwrap(),
            "#3167: restore must preserve the background classification"
        );
    }

    #[tokio::test]
    async fn cancel_active_background_turn_if_current_cancels_only_background() {
        let registry = ChannelMailboxRegistry::default();

        // (1) Background turn → cancelled, returns true, reason recorded.
        let bg = registry.handle(ChannelId::new(3_167_101));
        let bg_token = Arc::new(CancelToken::new());
        assert!(
            bg.try_start_turn_kinded(
                bg_token.clone(),
                UserId::new(1),
                MessageId::new(11),
                ActiveTurnKind::Background,
            )
            .await
        );
        assert!(
            bg.cancel_active_background_turn_if_current().await,
            "a background turn holding the slot must be cancelled (returns true)"
        );
        assert!(
            bg_token.cancelled.load(Ordering::Relaxed),
            "the background turn's token must be flipped cancelled"
        );
        assert_eq!(
            bg_token.cancel_source().as_deref(),
            Some("idle_queue_user_supersede_background"),
            "the supersede reason must be recorded in the same actor step"
        );

        // (2) Real user/agent turn → NEVER cancelled, returns false (no-op).
        let user = registry.handle(ChannelId::new(3_167_102));
        let user_token = Arc::new(CancelToken::new());
        assert!(
            user.try_start_turn(user_token.clone(), UserId::new(2), MessageId::new(22))
                .await
        );
        assert!(
            !user.cancel_active_background_turn_if_current().await,
            "a real user/agent turn must NOT be cancelled by a stale supersede (returns false)"
        );
        assert!(
            !user_token.cancelled.load(Ordering::Relaxed),
            "the real turn's token must remain un-cancelled — this is the TOCTOU fix"
        );
        assert!(
            user.has_active_turn().await.unwrap(),
            "the real turn must still hold the slot"
        );

        // (3) Idle slot → no-op, returns false.
        let idle = registry.handle(ChannelId::new(3_167_103));
        assert!(
            !idle.cancel_active_background_turn_if_current().await,
            "an idle slot is a no-op (returns false)"
        );
    }

    #[tokio::test]
    async fn cancel_active_background_turn_if_current_second_call_is_noop_false() {
        let registry = ChannelMailboxRegistry::default();
        let bg = registry.handle(ChannelId::new(3_167_301));
        let bg_token = Arc::new(CancelToken::new());
        assert!(
            bg.try_start_turn_kinded(
                bg_token.clone(),
                UserId::new(1),
                MessageId::new(11),
                ActiveTurnKind::Background,
            )
            .await
        );

        // First supersede performs the NEW cancel → true.
        assert!(
            bg.cancel_active_background_turn_if_current().await,
            "first supersede performs a NEW cancel and returns true"
        );
        assert!(bg_token.cancelled.load(Ordering::Relaxed));

        // The slot is still held by the (now cancelling) background turn — its
        // identity-guarded finalizer has not released it yet. A second supersede
        // must be a NO-OP and return false so the caller spawns NO new re-kick.
        assert!(
            !bg.cancel_active_background_turn_if_current().await,
            "#3167 BLOCKER-1: an already-cancelling background slot returns false (no hot-loop)"
        );
        // And a third, to prove it stays false (no livelock cadence).
        assert!(
            !bg.cancel_active_background_turn_if_current().await,
            "repeated supersede of an already-cancelling slot stays false"
        );
    }
}

#[cfg(test)]
mod no_ttl_evict_tests {
    use super::*;
    use queued_head::root_test_support::{ctx, root};
    use queued_head::v2::source_admission::{Admitted, Custody};

    #[test]
    fn very_old_intervention_survives_prune() {
        let _root = root();
        let channel = ChannelId::new(4_260_101);
        let (path, namespace) = v2_queue(&ctx(), channel).unwrap();
        let mut owner = queued_head::v2::Owner::adopt(path.clone(), namespace.clone()).unwrap();
        let original: PendingQueueItem = serde_json::from_value(serde_json::json!({
            "author_id":7,"message_id":76,"source_message_ids":[76],
            "channel_id":channel.get(),"queued_generation":5,"text":"old input",
            "created_at_wall_time_ms":1
        }))
        .unwrap();
        assert_eq!(
            Custody::new(&original).advance(&mut owner).unwrap(),
            Admitted::Queued
        );
        drop(owner);
        let reopened = queued_head::v2::Owner::adopt(path, namespace).unwrap();
        let front = reopened.front().expect("an old input remains a front");
        assert_eq!(front.1.message_id, 76);
        assert_eq!(front.1.created_at_wall_time_ms, Some(1));
        assert_eq!(reopened.snapshot.items.len(), 1);
    }
}

#[cfg(test)]
mod enqueue_refusal_reason_tests {
    use super::*;
    use queued_head::root_test_support::{ctx, human, root, run};
    use queued_head::v2::source_admission::{AdmitError, Admitted};

    fn item(channel: ChannelId, intervention: &Intervention) -> PendingQueueItem {
        pending_queue_persistence::pending_queue_item_from_intervention(
            intervention,
            channel,
            None,
            std::time::SystemTime::now(),
            Instant::now(),
        )
    }

    fn same_input(a: &PendingQueueItem, b: &PendingQueueItem) -> bool {
        a.author_id == b.author_id
            && a.message_id == b.message_id
            && a.source_message_ids == b.source_message_ids
            && a.text == b.text
    }

    async fn start(channel: ChannelId, message: u64) -> ChannelMailboxHandle {
        let handle = ChannelMailboxRegistry::default().handle(channel);
        let (path, namespace) = v2_queue(&ctx(), channel).unwrap();
        handle.v2_adopt(path, namespace).await.unwrap();
        assert!(
            handle
                .try_start_turn_kinded_with_persistence(
                    Arc::new(CancelToken::new()),
                    UserId::new(7),
                    MessageId::new(message),
                    ActiveTurnKind::UserOrAgent,
                    TurnAdmissionOrder::Immediate,
                    ctx()
                )
                .await
                .started
        );
        handle
    }

    #[test]
    fn active_turn_partial_source_id_is_stripped_and_tail_enqueued() {
        let _root = root();
        run(async {
            let channel = ChannelId::new(4_107_001);
            let handle = start(channel, 71).await;
            let mut incoming = human(72, 7, "active\nnew");
            incoming.source_message_ids = vec![MessageId::new(71), MessageId::new(72)];
            incoming.source_message_queued_generations = incoming
                .source_message_ids
                .iter()
                .map(|id| SourceMessageQueuedGeneration::user_instruction(*id, 5))
                .collect();
            incoming.source_text_segments = vec![
                SourceMessageTextSegment::new(MessageId::new(71), "active"),
                SourceMessageTextSegment::new(MessageId::new(72), "new"),
            ];
            let original = item(channel, &incoming);
            let first = handle
                .v2_resume_ticket_at_head(
                    original.clone(),
                    "partial-active".into(),
                    same_input,
                    false,
                    None,
                )
                .await
                .unwrap();
            assert_eq!(first.0, Admitted::Queued);
            let retry = handle
                .v2_resume_ticket_at_head(
                    original,
                    "partial-active".into(),
                    same_input,
                    false,
                    None,
                )
                .await
                .unwrap();
            assert_eq!(retry.0, Admitted::Duplicate);
            handle
                .v2_request(|slot| {
                    let owner = slot.as_ref().unwrap();
                    assert_eq!(owner.snapshot.items.len(), 1);
                    let tail = &owner.snapshot.items[0];
                    assert_eq!(tail.source_message_ids, [72]);
                    assert_eq!(tail.message_id, 72);
                    assert_eq!(tail.text, "new");
                    assert_eq!(owner.snapshot.admission_receipts.len(), 1);
                    Ok(())
                })
                .await
                .unwrap();
        });
    }

    #[test]
    fn mailbox_enqueue_refuses_active_turn_source_id() {
        let _root = root();
        run(async {
            let channel = ChannelId::new(4_107_002);
            let handle = start(channel, 73).await;
            let original = item(channel, &human(73, 7, "already running"));
            let refusal = handle
                .v2_resume_ticket_at_head(original, "active-only".into(), same_input, false, None)
                .await;
            assert!(matches!(refusal, Err(AdmitError::ClaimedSinceObservation)));
            assert!(handle.has_active_turn().await.unwrap());
            assert_eq!(handle.try_snapshot().await.unwrap().queue_depth(), 0);
        });
    }

    #[test]
    fn upload_bearing_interventions_are_not_deduped_by_empty_text() {
        let _root = root();
        run(async {
            let channel = ChannelId::new(4_107_003);
            let handle = ChannelMailboxRegistry::default().handle(channel);
            let (path, namespace) = v2_queue(&ctx(), channel).unwrap();
            handle.v2_adopt(path, namespace).await.unwrap();
            for (id, path) in [(74, "one.png"), (75, "two.png")] {
                let mut input = human(id, 7, "");
                input.pending_uploads = vec![format!("[File uploaded] {path}")];
                assert_eq!(
                    handle
                        .v2_admit_ticket(item(channel, &input), format!("upload-{id}"))
                        .await
                        .unwrap(),
                    Admitted::Queued
                );
            }
            handle
                .v2_request(|slot| {
                    let owner = slot.as_ref().unwrap();
                    assert_eq!(owner.snapshot.items.len(), 2);
                    assert_eq!(
                        owner
                            .snapshot
                            .items
                            .iter()
                            .map(|i| i.message_id)
                            .collect::<Vec<_>>(),
                        [74, 75]
                    );
                    assert_ne!(
                        owner.snapshot.items[0].pending_uploads,
                        owner.snapshot.items[1].pending_uploads
                    );
                    Ok(())
                })
                .await
                .unwrap();
        });
    }
}

#[cfg(test)]
mod persistence_tests {
    use super::test_support::lock_test_env;
    use super::*;
    use std::path::{Path, PathBuf};

    const AGENTDESK_ROOT_DIR_ENV: &str = "AGENTDESK_ROOT_DIR";

    struct EnvGuard {
        previous: Option<String>,
    }

    impl EnvGuard {
        fn set_root(root: &Path) -> Self {
            let previous = std::env::var(AGENTDESK_ROOT_DIR_ENV).ok();
            unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, root.to_str().unwrap()) };
            Self { previous }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            if let Some(previous) = self.previous.as_ref() {
                unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, previous) };
            } else {
                unsafe { std::env::remove_var(AGENTDESK_ROOT_DIR_ENV) };
            }
        }
    }

    fn queue_file_path(
        root: &Path,
        provider: &ProviderKind,
        token_hash: &str,
        channel_id: ChannelId,
    ) -> PathBuf {
        root.join("runtime")
            .join("discord_pending_queue")
            .join(provider.as_str())
            .join(token_hash)
            .join(format!("{}.json", channel_id.get()))
    }

    fn make_intervention(message_id: u64, text: &str) -> Intervention {
        super::test_support::make_intervention(message_id, text, Instant::now())
    }

    fn save_owner_items(
        provider: &ProviderKind,
        token: &str,
        channel: ChannelId,
        items: &[Intervention],
    ) -> queued_head::compat::SnapshotRead {
        let persistence = QueuePersistenceContext::new(provider, token, None);
        let (path, namespace) = v2_queue(&persistence, channel).unwrap();
        let mut owner = queued_head::v2::Owner::adopt(path, namespace).unwrap();
        for item in items {
            let item = pending_queue_persistence::pending_queue_item_from_intervention(
                item,
                channel,
                None,
                std::time::SystemTime::now(),
                Instant::now(),
            );
            assert!(owner.enqueue_fixture(&item).unwrap());
        }
        read_channel_queue(provider, token, channel)
            .unwrap()
            .unwrap()
    }

    #[test]
    fn pending_queue_roundtrip_preserves_author_is_bot() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        let provider = ProviderKind::Codex;
        let token_hash = "author_bot_roundtrip";
        let channel_id = ChannelId::new(4242);
        let message_id = MessageId::new(9001);
        let intervention = Intervention {
            author_id: UserId::new(100),
            author_is_bot: true,
            message_id,
            queued_generation: crate::services::discord::runtime_store::process_generation(),
            source_message_ids: vec![message_id],
            source_message_queued_generations: Vec::new(),
            source_text_segments: Vec::new(),
            text: "DISPATCH: restore me".to_string(),
            mode: InterventionMode::Soft,
            created_at: Instant::now(),
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: false,
            pending_uploads: Vec::new(),
        };

        let saved = save_owner_items(&provider, token_hash, channel_id, &[intervention]);
        assert!(saved.items[0].author_is_bot);
        let restored = read_channel_queue(&provider, token_hash, channel_id)
            .unwrap()
            .unwrap();
        assert!(
            pending_queue_item_to_intervention(
                restored.items[0].clone(),
                std::time::SystemTime::now(),
                Instant::now()
            )
            .author_is_bot
        );
    }

    #[test]
    fn pending_queue_roundtrip_preserves_upload_context() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        let provider = ProviderKind::Codex;
        let token_hash = "upload_context_roundtrip";
        let channel_id = ChannelId::new(2_840_001);
        let mut intervention = make_intervention(2_840_002, "");
        intervention.pending_uploads = vec![
            "[File uploaded] report.pdf → /runtime/discord_uploads/1/report.pdf (123 bytes)".into(),
        ];

        let saved = save_owner_items(
            &provider,
            token_hash,
            channel_id,
            std::slice::from_ref(&intervention),
        )
        .into_items();
        assert_eq!(saved[0].pending_uploads, intervention.pending_uploads);

        let stored = read_channel_queue(&provider, token_hash, channel_id)
            .unwrap()
            .unwrap()
            .into_items()
            .remove(0);
        let loaded = pending_queue_item_to_intervention(
            stored,
            std::time::SystemTime::now(),
            Instant::now(),
        );
        assert_eq!(
            loaded.pending_uploads, intervention.pending_uploads,
            "queued attachment-only turns must carry their own upload context"
        );
    }

    #[test]
    fn pending_queue_roundtrip_preserves_per_source_queued_generations() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        let provider = ProviderKind::Codex;
        let token_hash = "source_generation_roundtrip";
        let channel_id = ChannelId::new(2_840_011);
        let source_a = MessageId::new(2_840_012);
        let source_b = MessageId::new(2_840_013);
        let mut intervention = make_intervention(source_b.get(), "merged sources");
        intervention.queued_generation = 72;
        intervention.source_message_ids = vec![source_a, source_b];
        intervention.source_message_queued_generations = vec![
            SourceMessageQueuedGeneration::user_instruction(source_a, 71),
            SourceMessageQueuedGeneration::new(source_b, 72),
        ];

        let saved = save_owner_items(
            &provider,
            token_hash,
            channel_id,
            std::slice::from_ref(&intervention),
        )
        .into_items();
        assert_eq!(saved[0].source_message_queued_generations.len(), 2);
        assert_eq!(
            saved[0].source_message_queued_generations[0].message_id,
            source_a.get()
        );
        assert_eq!(
            saved[0].source_message_queued_generations[0].queued_generation,
            71
        );
        assert!(saved[0].source_message_queued_generations[0].preserve_on_cancel);
        assert_eq!(
            saved[0].source_message_queued_generations[1].message_id,
            source_b.get()
        );
        assert_eq!(
            saved[0].source_message_queued_generations[1].queued_generation,
            72
        );

        let stored = read_channel_queue(&provider, token_hash, channel_id)
            .unwrap()
            .unwrap()
            .into_items()
            .remove(0);
        let loaded_sources = pending_queue_item_to_intervention(
            stored,
            std::time::SystemTime::now(),
            Instant::now(),
        )
        .source_message_queued_generations();
        assert_eq!(
            loaded_sources
                .iter()
                .map(|source| {
                    (
                        source.message_id,
                        source.queued_generation,
                        source.preserve_on_cancel,
                    )
                })
                .collect::<Vec<_>>(),
            vec![(source_a, 71, true), (source_b, 72, false)]
        );
    }

    #[test]
    fn retired_v1_source_generation_array_is_not_migrated_or_overwritten() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        let provider = ProviderKind::Codex;
        let token_hash = "legacy_single_generation_sources";
        let channel_id = ChannelId::new(2_840_021);
        let source_a = MessageId::new(2_840_022);
        let source_b = MessageId::new(2_840_023);
        let path = queue_file_path(tmp.path(), &provider, token_hash, channel_id);
        std::fs::create_dir_all(path.parent().expect("queue parent")).unwrap();
        let legacy = serde_json::json!([
            {
                "author_id": 100,
                "author_is_bot": false,
                "message_id": source_b.get(),
                "queued_generation": 81,
                "source_message_ids": [source_a.get(), source_b.get()],
                "text": "legacy merged row",
                "reply_context": null,
                "has_reply_boundary": false,
                "merge_consecutive": true
            }
        ]);
        std::fs::write(&path, serde_json::to_string_pretty(&legacy).unwrap()).unwrap();

        let before = std::fs::read(&path).unwrap();
        assert!(read_channel_queue(&provider, token_hash, channel_id).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

#[cfg(test)]
mod purge_queue_tests {
    use std::sync::Arc;

    use poise::serenity_prelude::{ChannelId, MessageId, UserId};

    use crate::services::provider::ProviderKind;
    use crate::services::turn_orchestrator::{
        CancelToken, ChannelMailboxRegistry, QueuePersistenceContext,
    };

    #[tokio::test]
    async fn purge_queue_is_idempotent_on_empty_mailbox() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let provider = ProviderKind::Claude;
        let registry = ChannelMailboxRegistry::default();
        let channel_id = ChannelId::new(2707);
        let handle = registry.handle(channel_id);
        let persistence =
            QueuePersistenceContext::new(&provider, "mailbox-purge-idempotent-2706", None);

        let drained_first = handle.purge_queue(persistence.clone(), false).await;
        let drained_second = handle.purge_queue(persistence, false).await;
        assert_eq!(drained_first.drained, 0);
        assert_eq!(drained_second.drained, 0);
        assert_eq!(handle.snapshot().await.queue_depth(), 0);
        assert!(!drained_first.queued_head_refused && !drained_second.queued_head_refused);
    }

    // #3029(D): a force purge (clear_cancelled_active_anchor=true) against an
    // already-cancelled active turn releases the anchor so the next dispatch
    // is not blocked by a stale cancel_token / active_user_message_id.
    #[tokio::test]
    async fn force_purge_clears_cancelled_active_anchor() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let provider = ProviderKind::Claude;
        let registry = ChannelMailboxRegistry::default();
        let channel_id = ChannelId::new(30290);
        let handle = registry.handle(channel_id);
        let persistence = QueuePersistenceContext::new(&provider, "mailbox-force-purge-3029", None);

        let active_token = Arc::new(CancelToken::new());
        handle
            .restore_active_turn(active_token.clone(), UserId::new(7), MessageId::new(70))
            .await;
        // The force path flips `cancelled` (via cancel_active_token) before
        // purging; emulate that here.
        active_token
            .cancelled
            .store(true, std::sync::atomic::Ordering::Relaxed);

        let purge = handle.purge_queue(persistence, true).await;
        assert!(
            purge.cleared_active_anchor,
            "force purge must release a cancelled active-turn anchor (#3029 D)"
        );
        assert!(
            handle.cancel_token().await.unwrap().is_none(),
            "cancelled active anchor must be cleared after force purge"
        );
    }

    // #3029(D) / #2706: a force purge must NOT clear the anchor of a fresh,
    // *uncancelled* turn that raced into the actor after the force-kill —
    // otherwise force=true would collaterally cancel the new turn.
    #[tokio::test]
    async fn force_purge_preserves_uncancelled_active_anchor() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let provider = ProviderKind::Claude;
        let registry = ChannelMailboxRegistry::default();
        let channel_id = ChannelId::new(30291);
        let handle = registry.handle(channel_id);
        let persistence =
            QueuePersistenceContext::new(&provider, "mailbox-force-purge-fresh-3029", None);

        let fresh_token = Arc::new(CancelToken::new());
        handle
            .restore_active_turn(fresh_token.clone(), UserId::new(7), MessageId::new(71))
            .await;
        // Token is NOT cancelled — represents a fresh turn that raced in.

        let purge = handle.purge_queue(persistence, true).await;
        assert!(
            !purge.cleared_active_anchor,
            "uncancelled fresh turn must keep its anchor (#2706 no-collateral-cancel)"
        );
        let surviving = handle.cancel_token().await.unwrap();
        assert!(surviving.is_some());
        assert!(Arc::ptr_eq(&surviving.unwrap(), &fresh_token));
    }
}

#[cfg(test)]
mod finish_cancelled_turn_tests {
    use std::sync::Arc;

    use poise::serenity_prelude::{ChannelId, MessageId, UserId};

    use crate::services::provider::ProviderKind;
    use crate::services::turn_orchestrator::test_support::TEST_ENV_LOCK;
    use crate::services::turn_orchestrator::{
        CancelToken, ChannelMailboxRegistry, pending_queue_file_path,
    };

    // SAFETY (await_holding_lock): `TEST_ENV_LOCK` serializes env-mutating tests
    // and must stay held across the awaits. Test-only.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn finish_cancelled_turn_clears_cancelled_active_without_rehydrating_queue() {
        let _lock = match TEST_ENV_LOCK.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let tmp = tempfile::tempdir().unwrap();
        let _root_env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            tmp.path(),
        );
        checkpoint(&[("AGENTDESK_ROOT_DIR", tmp.path().as_os_str())]);

        let provider = ProviderKind::Codex;
        let token_hash = "finish-cancelled-no-rehydrate";
        let channel_id = ChannelId::new(2_997_001);
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(channel_id);
        let path = pending_queue_file_path(&provider, token_hash, channel_id).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let before = br#"[{"author_id":7,"message_id":30,"text":"disk-only queued prompt"}]"#;
        std::fs::write(&path, before).unwrap();

        let token = Arc::new(CancelToken::new());
        token
            .cancelled
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(
            handle
                .try_start_turn(token.clone(), UserId::new(7), MessageId::new(70))
                .await
        );

        let finished = handle.finish_cancelled_turn().await;

        assert!(
            finished
                .removed_token
                .as_ref()
                .is_some_and(|removed| Arc::ptr_eq(removed, &token)),
            "removed_token tells recovery it may decrement global_active",
        );
        assert!(!finished.has_pending);
        assert!(finished.mailbox_online);
        let snapshot = handle.snapshot().await;
        assert!(snapshot.cancel_token.is_none());
        assert!(snapshot.active_user_message_id.is_none());
        assert!(snapshot.v2_queue.is_none());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    use crate::config::test_env::panic_probe::{assert_root_restored, checkpoint};

    #[test]
    fn cancelled_turn_cleanup_restores_env_after_panic_present() {
        assert_root_restored(
            true,
            finish_cancelled_turn_clears_cancelled_active_without_rehydrating_queue,
        );
    }

    #[test]
    fn cancelled_turn_cleanup_restores_env_after_panic_absent() {
        assert_root_restored(
            false,
            finish_cancelled_turn_clears_cancelled_active_without_rehydrating_queue,
        );
    }

    #[tokio::test]
    async fn finish_cancelled_turn_preserves_uncancelled_active_turn() {
        let registry = ChannelMailboxRegistry::default();
        let channel_id = ChannelId::new(2_997_002);
        let handle = registry.handle(channel_id);
        let token = Arc::new(CancelToken::new());

        assert!(
            handle
                .try_start_turn(token.clone(), UserId::new(7), MessageId::new(71))
                .await
        );

        let finished = handle.finish_cancelled_turn().await;

        assert!(finished.removed_token.is_none());
        assert!(finished.mailbox_online);
        let snapshot = handle.snapshot().await;
        assert!(
            snapshot
                .cancel_token
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &token)),
            "fresh active turn must survive a stale finish_cancelled_turn call",
        );
        assert_eq!(snapshot.active_user_message_id, Some(MessageId::new(71)));
    }

    #[tokio::test]
    async fn finish_cancelled_turn_is_noop_when_mailbox_is_idle() {
        let registry = ChannelMailboxRegistry::default();
        let channel_id = ChannelId::new(2_997_003);
        let handle = registry.handle(channel_id);

        let finished = handle.finish_cancelled_turn().await;

        assert!(finished.removed_token.is_none());
        assert!(finished.mailbox_online);
        let snapshot = handle.snapshot().await;
        assert!(snapshot.cancel_token.is_none());
        assert!(snapshot.active_user_message_id.is_none());
    }
}

#[cfg(test)]
mod recovery_done_signal_tests {
    use super::*;

    /// #2443 — verify the latch-then-wait race-free contract.
    #[tokio::test]
    async fn recovery_done_latch_short_circuits_late_subscribers() {
        let signal = RecoveryDoneSignal::new();
        signal.mark_done();
        // Subscriber registers AFTER mark_done — must still complete.
        tokio::time::timeout(std::time::Duration::from_millis(100), signal.wait())
            .await
            .expect("late subscriber should observe latched done state");
    }

    /// #2443 — verify the reset clears the latch so the next recovery
    /// cycle's watcher does not see a stale signal.
    #[tokio::test]
    async fn recovery_done_reset_unlatches_for_next_cycle() {
        let signal = std::sync::Arc::new(RecoveryDoneSignal::new());
        signal.mark_done();
        signal.reset();
        // After reset, wait should NOT short-circuit — must time out.
        let result =
            tokio::time::timeout(std::time::Duration::from_millis(50), signal.wait()).await;
        assert!(
            result.is_err(),
            "reset() should clear the latch so subsequent waits block until next mark_done"
        );
        // Now fire mark_done in a background task and confirm a fresh
        // waiter wakes up.
        let signal_for_task = signal.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            signal_for_task.mark_done();
        });
        tokio::time::timeout(std::time::Duration::from_millis(500), signal.wait())
            .await
            .expect("wait after reset should resolve when mark_done fires again");
    }

    /// #2443 — global resolution path used by watchers/lifecycle.rs.
    #[tokio::test]
    async fn registry_recovery_done_is_globally_resolvable() {
        let registry = ChannelMailboxRegistry::default();
        let channel_id = ChannelId::new(99_443);
        let signal = registry.recovery_done(channel_id);
        let resolved = ChannelMailboxRegistry::global_handle(channel_id).expect("global handle");
        // Identity check via mark_done propagation: marking one wakes
        // the other if they point to the same underlying Arc.
        signal.mark_done();
        tokio::time::timeout(
            std::time::Duration::from_millis(50),
            resolved.recovery_done().wait(),
        )
        .await
        .expect("the global handle should carry the same recovery signal");
    }
}
