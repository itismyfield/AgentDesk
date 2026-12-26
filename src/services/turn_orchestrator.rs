use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use poise::serenity_prelude as serenity;
use serenity::{ChannelId, MessageId, UserId};
use tokio::sync::{mpsc, oneshot};

use crate::services::provider::cancel_token_claude_interrupt::StopCancel;
use crate::services::provider::{CancelToken, ProviderKind};

mod active_source_dedup;
mod actor_lifetime;
mod claim_observation;
mod clear_channel;
mod clear_fence;
mod closed_verdict;
mod dispatch_cleanup;
mod dispatch_reservation;
pub mod effort_intent;
mod episode_identity;
mod front_requeue;
mod headless_start;
mod herdr_user_stop;
#[cfg(unix)]
mod http_terminate;
mod inbound_order;
mod incarnation;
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
mod overflow;
mod pending_queue_persistence;
mod queue_cancellation;
mod queue_enqueue;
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
use active_source_dedup::{
    intervention_has_active_source, intervention_sources_all_match_active,
    purge_active_source_from_queue, strip_source_message_id_from_intervention,
};
pub use actor_lifetime::RecoveryDoneSignal;
pub use claim_observation::ClaimObservation;
#[cfg(any(test, feature = "test-support"))]
pub use claim_observation::RECENT_CLAIMS_CAP;
pub use dispatch_reservation::{
    PENDING_USER_DISPATCH_LEASE_ORPHAN_AFTER, VALVE_CLEARED_DISPATCH_MARKER_GRACE, is_queue_unread,
};
use dispatch_reservation::{
    abandon_pending_dispatch_reservation, absorb_disk_queue, absorb_disk_queue_error,
    clear_pending_user_dispatch, clear_stale_pending_dispatch_reservation,
    consume_pending_dispatch_marker_if_matches, hydrate_pending_queue_from_disk_if_present,
    merge_pending_dispatch_marker_into_state, merge_restored_queue_items,
    pending_dispatch_lease_is_orphaned, reconcile_pending_dispatch_marker_before_take_next,
    record_valve_cleared_pending_dispatch, set_pending_user_dispatch,
    settle_pending_dispatch_on_claim,
};
pub use episode_identity::TokenFinish;
use episode_identity::{matching_cancel_token, persist_queue_or_restore};
pub use headless_start::{
    HeadlessTurnStartError, HeadlessTurnStartOutcome, HeadlessTurnStartStatus,
};
#[cfg(test)]
use inbound_order::INBOUND_ORDER_FAIL_OPEN_AFTER;
pub use inbound_order::TurnAdmissionOrder;
use inbound_order::{claim_yields, pause_inbound_stall_for_turn};
pub use intervention::{Intervention, InterventionMode, SourceMessageTextSegment};
use lease_release::release_active_turn_anchor;
use overflow::drain_head_overflow;
#[cfg(any(test, feature = "test-support"))]
use pending_queue_persistence::load_channel_pending_queue;
pub use pending_queue_persistence::queued_recovery::{read_channel_queue, v2_held_sources};
#[cfg(any(test, feature = "test-support"))]
pub use pending_queue_persistence::save_channel_queue;
#[cfg(unix)]
pub use pending_queue_persistence::v2_channels;
pub use pending_queue_persistence::{
    PendingDispatchMarker, PendingQueueItem, boot_queue_channels, channel_queue_files_present,
    cleanup_stale_pending_queue_tmp_files_all_tokens, joined_intervention,
    load_channel_pending_dispatch_marker, load_channel_pending_dispatch_marker_checked,
    load_channel_pending_queue_checked, load_pending_dispatch_markers, load_pending_queues,
    pending_queue_file_path, pending_queue_item_to_intervention, persisted_holds_input,
    remove_channel_pending_queue_files_all_tokens, save_channel_pending_dispatch_marker,
    warn_legacy_pending_queue_files,
};
#[cfg(test)]
use pending_queue_persistence::{
    cleanup_stale_pending_queue_tmp_files_in_dir, cleanup_stale_pending_queue_tmp_files_under_root,
};
use pending_queue_persistence::{log_queue_persistence_rollback, persist_queue};
use queue_cancellation::{
    cancel_soft_intervention_by_primary_message_id, dequeue_next_soft_intervention,
    has_soft_intervention,
};
use queue_enqueue::enqueue_behind;
#[cfg(any(test, feature = "test-support"))]
pub use queue_enqueue::enqueue_intervention;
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
pub type OwnerFront = (Option<String>, PendingQueueItem);
#[derive(Clone, Debug)]
pub enum TakeHeadCondition {
    #[cfg(any(test, feature = "test-support"))]
    Unchecked,
    Observed(Option<QueueIdentity>),
}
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
pub const INTERVENTION_DEDUP_WINDOW: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueExitKind {
    Cancelled,
    Superseded,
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

fn prune_interventions(queue: &mut Vec<Intervention>) -> Vec<QueueExitEvent> {
    prune_interventions_at(queue, Instant::now())
}

fn prune_interventions_at(queue: &mut Vec<Intervention>, now: Instant) -> Vec<QueueExitEvent> {
    let _ = now;
    drain_head_overflow(queue)
}

fn intervention_age_since(last: &Intervention, current: &Intervention) -> Duration {
    current
        .created_at
        .checked_duration_since(last.created_at)
        .unwrap_or_default()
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

fn ensure_source_text_segments(intervention: &mut Intervention) {
    intervention.source_text_segments = intervention.source_text_segments();
}

fn ensure_source_message_ids(intervention: &mut Intervention) {
    if intervention.source_message_ids.is_empty() {
        intervention
            .source_message_ids
            .push(intervention.message_id);
    }
    intervention.source_message_queued_generations =
        intervention.source_message_queued_generations();
    ensure_source_text_segments(intervention);
}

fn push_unique_message_ids(
    existing: &mut Vec<MessageId>,
    incoming: impl IntoIterator<Item = MessageId>,
) {
    for message_id in incoming {
        if !existing.contains(&message_id) {
            existing.push(message_id);
        }
    }
}

fn push_unique_source_message_queued_generations(
    existing: &mut Vec<SourceMessageQueuedGeneration>,
    incoming: impl IntoIterator<Item = SourceMessageQueuedGeneration>,
) {
    for incoming in incoming {
        if !existing
            .iter()
            .any(|owner| owner.message_id == incoming.message_id)
        {
            existing.push(incoming);
        }
    }
}

fn push_unique_source_text_segments(
    existing: &mut Vec<SourceMessageTextSegment>,
    incoming: impl IntoIterator<Item = SourceMessageTextSegment>,
) {
    for incoming in incoming {
        if !existing
            .iter()
            .any(|segment| segment.message_id == incoming.message_id)
        {
            existing.push(incoming);
        }
    }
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

#[derive(Clone, Debug, Default)]
pub struct HydratePendingQueueResult {
    pub absorbed: usize,
    pub queue_len_after: usize,
    pub persistence_error: Option<String>,
}

#[cfg(any(test, feature = "test-support"))]
pub fn load_channel_pending_queue_for_tests(
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: ChannelId,
) -> (Vec<Intervention>, Option<ChannelId>) {
    load_channel_pending_queue(provider, token_hash, channel_id)
}

pub use clear_fence::DispatchLease;
type DispatchReleased = Box<dyn FnOnce(std::sync::Weak<DispatchLease>) + Send + Sync>;
type QueueWake = Box<dyn FnOnce() + Send + Sync>;

#[derive(Clone, Default)]
pub struct ChannelMailboxSnapshot {
    pub cancel_token: Option<Arc<CancelToken>>,
    pub active_request_owner: Option<UserId>,
    pub active_user_message_id: Option<MessageId>,
    pub active_turn_nonce: Option<String>,
    pub active_turn_kind: ActiveTurnKind,
    pub intervention_queue: Vec<Intervention>,
    pub v2_queue: Option<(usize, bool)>,
    #[cfg(unix)]
    pub v2_front: Option<queued_head::v2_types::FrontState>,
    pub pending_user_dispatch: Option<MessageId>,
    pub pending_user_dispatch_source_ids: Vec<MessageId>,
    pub active_absorbed_source_ids: Vec<MessageId>,
    pub claim_observation: ClaimObservation,
    pub pending_user_dispatch_orphaned_at: Option<Instant>,
    pub pending_user_dispatch_lease_held_by_caller: bool,
    pub recently_valve_cleared_dispatch: Option<(MessageId, Instant)>,
    pub recovery_started_at: Option<Instant>,
    pub turn_started_at: Option<DateTime<Utc>>,
}

impl ChannelMailboxSnapshot {
    pub fn queue_depth(&self) -> usize {
        self.v2_queue.map_or(self.intervention_queue.len(), |q| q.0)
    }
}

#[derive(Default)]
pub struct FinishTurnResult {
    pub removed_token: Option<Arc<CancelToken>>,
    pub has_pending: bool,
    pub mailbox_online: bool,
    pub queue_exit_events: Vec<QueueExitEvent>,
    #[allow(dead_code)]
    pub persistence_error: Option<String>,
}

#[derive(Default)]
pub struct ClearChannelResult {
    pub removed_token: Option<Arc<CancelToken>>,
    pub queue_exit_events: Vec<QueueExitEvent>,
    pub discarded_message_ids: Vec<MessageId>,
    pub retained_message_ids: Vec<MessageId>,
    pub persistence: clear_channel::ClearPersistence,
    pub removed_inputs: Vec<Intervention>,
}

#[derive(Default)]
pub struct CancelActiveTurnResult {
    pub token: Option<Arc<CancelToken>>,
    pub already_stopping: bool,
}

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum EnqueueRefusalReason {
        AlreadyActiveTurn => "already_active_turn",
        AbsorbedByActiveTurn => "absorbed_by_active_turn",
        ClaimedSinceObservation => "claimed_since_observation",
        SourceIdAlreadyQueued => "source_id_already_queued",
        SourceIdPendingOrActive => "source_id_pending_or_active",
        SupersededByClear => "superseded_by_clear",
        LastItemDedup => "last_item_dedup",
        ActorUnreachable => "actor_unreachable",
        MailboxClosed => "mailbox_closed",
        RecoveryQueueFull => "recovery_queue_full",
    }
    pub fn as_str(self) -> &'static str
);

pub struct EnqueueInterventionResult {
    pub enqueued: bool,
    pub merged: bool,
    pub refusal_reason: Option<EnqueueRefusalReason>,
    pub queue_exit_events: Vec<QueueExitEvent>,
    pub persistence_error: Option<String>,
}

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
    #[allow(dead_code)]
    pub persistence_error: Option<String>,
}

pub use queue_cancellation::TakeNextSoftResult;

pub struct RequeueInterventionResult {
    pub enqueued: bool,
    pub refusal_reason: Option<EnqueueRefusalReason>,
    pub queue_exit_events: Vec<QueueExitEvent>,
    pub persistence_error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MailboxUnreachable;

#[derive(Clone)]
pub struct ChannelMailboxHandle {
    sender: mpsc::UnboundedSender<ChannelMailboxMsg>,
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

    #[cfg(any(test, feature = "test-support"))]
    pub async fn take_next_soft(&self, persistence: QueuePersistenceContext) -> TakeNextSoftResult {
        self.take_soft_matching(persistence, None).await
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) async fn take_soft_matching(
        &self,
        persistence: QueuePersistenceContext,
        primary_message_id: Option<MessageId>,
    ) -> TakeNextSoftResult {
        self.take_soft_matching_or_refused(
            persistence,
            primary_message_id,
            TakeHeadCondition::Unchecked,
            || {},
        )
        .await
        .unwrap_or(TakeNextSoftResult {
            selection_stale: false,
            intervention: None,
            dispatch_lease: None,
            has_more: false,
            queue_len_after: 0,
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

    #[cfg(any(test, feature = "test-support"))]
    pub async fn replace_queue(
        &self,
        queue: Vec<Intervention>,
        persistence: QueuePersistenceContext,
    ) {
        let _ = self
            .request(|reply| ChannelMailboxMsg::ReplaceQueue {
                queue,
                persistence,
                reply,
            })
            .await;
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn hydrate_pending_queue_from_disk(
        &self,
        persistence: QueuePersistenceContext,
    ) -> HydratePendingQueueResult {
        self.hydrate_pending_queue_from_disk_or_refused(persistence)
            .await
            .unwrap_or_default()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn merge_restored_queue_items(
        &self,
        items: Vec<Intervention>,
        persistence: QueuePersistenceContext,
    ) -> HydratePendingQueueResult {
        self.merge_restored_queue_items_or_refused(items, persistence)
            .await
            .unwrap_or_default()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn merge_restored_dispatch_marker(
        &self,
        marker: Intervention,
        persistence: QueuePersistenceContext,
    ) -> HydratePendingQueueResult {
        self.merge_restored_dispatch_marker_or_refused(marker, persistence)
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

    #[cfg(any(test, feature = "test-support"))]
    pub async fn age_inbound_waits_for_test(&self, age: Duration) {
        let _ = self
            .request(|reply| ChannelMailboxMsg::AgeInboundWaitsForTest { age, reply })
            .await;
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn age_valve_cleared_dispatch_for_test(&self, age: Duration) {
        let _ = self
            .request(|reply| ChannelMailboxMsg::AgeValveClearedDispatchForTest { age, reply })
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
    CancelActiveTurnIfCurrentUnlessHerdr {
        expected_token: Arc<CancelToken>,
        reason: String,
        reply: oneshot::Sender<StopCancel>,
    },
    CancelActiveBackgroundTurnIfCurrent {
        reply: oneshot::Sender<bool>,
    },
    TryStartTurn {
        cancel_token: Arc<CancelToken>,
        request_owner: UserId,
        user_message_id: MessageId,
        turn_kind: ActiveTurnKind,
        admission_order: TurnAdmissionOrder,
        fence_episode: Option<Option<String>>,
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
    Enqueue {
        intervention: Intervention,
        persistence: QueuePersistenceContext,
        observed: Option<ClaimObservation>,
        history: bool,
        reply: oneshot::Sender<EnqueueInterventionResult>,
    },
    HasPendingSoftQueue {
        persistence: QueuePersistenceContext,
        reply: oneshot::Sender<HasPendingSoftQueueResult>,
    },
    DispatchDropped(std::sync::Weak<DispatchLease>),
    TakeNextSoft {
        on_drop: DispatchReleased,
        wake: QueueWake,
        persistence: QueuePersistenceContext,
        primary_message_id: Option<MessageId>,
        head_condition: TakeHeadCondition,
        reply: closed_verdict::VerdictReply<TakeNextSoftResult>,
    },
    RequeueFront {
        intervention: Intervention,
        persistence: QueuePersistenceContext,
        dispatch_lease: Option<Arc<DispatchLease>>,
        preserve_marker: bool,
        reply: oneshot::Sender<RequeueInterventionResult>,
    },
    AbandonPendingDispatch {
        user_message_id: MessageId,
        dispatch_lease: Option<Arc<DispatchLease>>,
        persistence: QueuePersistenceContext,
        reply: oneshot::Sender<bool>,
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
    PurgeQueue {
        persistence: QueuePersistenceContext,
        clear_cancelled_active_anchor: bool,
        reply: oneshot::Sender<PurgeQueueResult>,
    },
    #[cfg(unix)]
    PurgeQueueIfUnchanged(checked_purge::CheckedPurgeRequest),
    #[cfg(unix)]
    CaptureOwnQueue(checked_purge::OwnCaptureRequest),
    #[cfg(any(test, feature = "test-support"))]
    ReplaceQueue {
        queue: Vec<Intervention>,
        persistence: QueuePersistenceContext,
        reply: oneshot::Sender<()>,
    },
    HydratePendingQueueFromDisk {
        persistence: QueuePersistenceContext,
        reply: closed_verdict::VerdictReply<HydratePendingQueueResult>,
    },
    MergeRestoredQueueItems {
        items: Vec<Intervention>,
        persistence: QueuePersistenceContext,
        reply: closed_verdict::VerdictReply<HydratePendingQueueResult>,
    },
    MergeRestoredDispatchMarker {
        marker: Intervention,
        persistence: QueuePersistenceContext,
        reply: closed_verdict::VerdictReply<HydratePendingQueueResult>,
    },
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
    #[cfg(any(test, feature = "test-support"))]
    AgeInboundWaitsForTest {
        age: Duration,
        reply: oneshot::Sender<()>,
    },
    #[cfg(any(test, feature = "test-support"))]
    AgeValveClearedDispatchForTest {
        age: Duration,
        reply: oneshot::Sender<()>,
    },
    CloseIfIdle {
        purge: Box<registry_purge::IdlePurge>,
        reply: oneshot::Sender<registry_purge::MailboxPurgeOutcome>,
    },
    Injection(injected_inputs::InjectionMsg),
}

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
    active_turn_kind: ActiveTurnKind,
    intervention_queue: Vec<Intervention>,
    pending_user_dispatch: Option<MessageId>,
    pending_user_dispatch_source_ids: Vec<MessageId>,
    active_absorbed_source_ids: Vec<MessageId>,
    claim_log: claim_observation::ClaimLog,
    pending_user_dispatch_lease: Option<std::sync::Weak<DispatchLease>>,
    pending_user_dispatch_persistence: Option<QueuePersistenceContext>,
    pending_user_dispatch_original: Option<Intervention>,
    pending_user_dispatch_wake: Option<QueueWake>,
    pending_user_dispatch_orphaned_at: Option<Instant>,
    inbound_stall_ends_at: Option<Instant>,
    inbound_restore_streak: inbound_order::HeadRestoreStreak,
    recently_valve_cleared_dispatch: Option<(MessageId, Instant)>,
    last_persistence: Option<QueuePersistenceContext>,
    recovery_started_at: Option<Instant>,
    closed: bool,
    turn_started_at: Option<DateTime<Utc>>,
    turn_started_instant: Option<Instant>,
    remint_fence: remint_fence::FenceCell,
    queued_head: queued_head::HeadLedger,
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
            has_pending: self
                .intervention_queue
                .iter()
                .any(|item| item.mode == InterventionMode::Soft),
            mailbox_online: true,
            ..Default::default()
        }
    }
}

fn finalize_turn_state(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    persistence: Option<&QueuePersistenceContext>,
    preserve_queue: bool,
) -> FinishTurnResult {
    let removed_token = release_active_turn_anchor(
        state,
        channel_id,
        persistence.map(|context| &context.provider),
    );
    if preserve_queue || state.intervention_queue.is_empty() {
        return FinishTurnResult {
            removed_token,
            ..state.finish_status()
        };
    }
    let previous = persistence.map(|_| state.intervention_queue.clone());
    let pending = has_soft_intervention(&mut state.intervention_queue);
    if let Some((context, queue)) = persistence.zip(previous)
        && let Err(error) =
            persist_queue_or_restore(state, channel_id, context, queue, "finish_turn")
    {
        return FinishTurnResult {
            removed_token,
            persistence_error: Some(error),
            ..state.finish_status()
        };
    }
    FinishTurnResult {
        removed_token,
        has_pending: pending.has_pending,
        mailbox_online: true,
        queue_exit_events: pending.queue_exit_events,
        persistence_error: None,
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
    let cleared_active_anchor = clear_cancelled_active_anchor && state.active_cancelled();
    let allowed = queued_head::refuse_destructive(state, channel_id, &persistence).and_then(|()| {
        if cleared_active_anchor {
            state.permit_ordinary_release()
        } else {
            Ok(())
        }
    });
    if let Err(error) = allowed {
        tracing::warn!(%channel_id, %error, "mailbox purge refused");
        let _ = reply.send(PurgeQueueResult {
            queued_head_refused: true,
            own_files_removed: Some(0),
            queue_len_after: state.intervention_queue.len(),
            ..Default::default()
        });
        return;
    }
    if cleared_active_anchor {
        release_active_turn_anchor(state, channel_id, Some(&persistence.provider));
    }
    state.last_persistence = Some(persistence.clone());
    let disk_files_removed =
        remove_channel_pending_queue_files_all_tokens(&persistence.provider, channel_id);
    let own_files_present =
        channel_queue_files_present(&persistence.provider, &persistence.token_hash, channel_id);
    let previous_queue = state.intervention_queue.clone();
    let keep = queued_head::protected_len(state, channel_id, &persistence);
    let drained = state.intervention_queue.drain(keep..).count();
    let purge_persisted = persist_queue_or_restore(
        state,
        channel_id,
        &persistence,
        previous_queue,
        "purge_queue",
    )
    .is_ok();
    let drained = if purge_persisted { drained } else { 0 };
    if purge_persisted {
        state.discard_dispatch();
        if let Err(error) = pending_queue_persistence::remove_channel_pending_dispatch_marker(
            &persistence.provider,
            &persistence.token_hash,
            channel_id,
        ) {
            tracing::warn!(%channel_id, %error, "cannot purge pending dispatch marker");
        }
    }
    if cleared_active_anchor {
        mark_turn_finished_signal_done(channel_id);
    }
    let _ = reply.send(PurgeQueueResult {
        drained,
        disk_files_removed,
        cleared_active_anchor,
        own_files_removed: if purge_persisted {
            own_files_present
        } else {
            Some(0)
        },
        queue_len_after: state.intervention_queue.len(),
        queued_head_refused: false,
    });
}

fn input_mailbox_step(
    mut state: ChannelMailboxState,
    channel_id: ChannelId,
    msg: ChannelMailboxMsg,
    own_recovery_done: &Arc<RecoveryDoneSignal>,
) -> ChannelMailboxState {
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
            let fence = &state.remint_fence;
            let refused_released_episode = fence_episode
                .is_some_and(|episode| fence.refuses(user_message_id, episode.as_deref()));
            let idle = state.cancel_token.is_none()
                && !refused_released_episode
                && !state.remint_fence.refuses_discarded(&[user_message_id]);
            let yields = idle
                && (queued_head::blocks_claims(
                    &mut state,
                    (channel_id, persistence.as_ref()),
                    (user_message_id.get(), admission_order, owner_front.as_ref()),
                ) || claim_yields(&mut state, turn_kind, user_message_id, admission_order));
            let mut queue_exit_events = Vec::new();
            let mut persistence_error = None;
            let can_start = idle && !yields;
            if can_start && turn_kind == ActiveTurnKind::UserOrAgent {
                let previous_queue = state.intervention_queue.clone();
                queue_exit_events =
                    purge_active_source_from_queue(&mut state.intervention_queue, user_message_id);
                if !queue_exit_events.is_empty()
                    && let Some(persistence) = persistence.as_ref()
                    && let Err(error) = persist_queue_or_restore(
                        &mut state,
                        channel_id,
                        persistence,
                        previous_queue,
                        "try_start_turn_active_source_purge",
                    )
                {
                    queue_exit_events.clear();
                    persistence_error = Some(error);
                } else {
                    persistence_error =
                        settle_pending_dispatch_on_claim(&mut state, channel_id, user_message_id)
                            .err();
                }
            }
            let _ = reply.send(TryStartTurnResult {
                refused_released_episode,
                started: if !can_start || persistence_error.is_some() {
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
                    state.active_turn_kind = turn_kind;
                    state.record_claim();
                    state.recovery_started_at = None;
                    state.turn_started_at = Some(Utc::now());
                    state.turn_started_instant = Some(Instant::now());
                    true
                },
                absorbed_source_ids: state.active_absorbed_source_ids.clone(),
                queue_exit_events,
                persistence_error,
            });
        }
        ChannelMailboxMsg::RecoveryKickoff {
            cancel_token,
            request_owner,
            user_message_id,
            reply,
        } => {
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
        ChannelMailboxMsg::Enqueue {
            mut intervention,
            persistence,
            observed,
            history,
            reply,
        } => {
            state.last_persistence = Some(persistence.clone());
            ensure_source_message_ids(&mut intervention);
            if let Some(reason) = state.enqueue_refusal(&intervention, observed) {
                let _ = reply.send(EnqueueInterventionResult::refused(reason, Vec::new()));
                return state;
            }
            let hydrate_result =
                hydrate_pending_queue_from_disk_if_present(&mut state, channel_id, &persistence);
            if let Some(error) = hydrate_result.persistence_error {
                let _ = reply.send(EnqueueInterventionResult {
                    enqueued: false,
                    merged: false,
                    refusal_reason: None,
                    queue_exit_events: Vec::new(),
                    persistence_error: Some(error),
                });
                return state;
            }
            if queued_head::all_sources_submitted(&state, &intervention) {
                let reason = EnqueueRefusalReason::AlreadyActiveTurn;
                let _ = reply.send(EnqueueInterventionResult::refused(reason, Vec::new()));
                return state;
            }
            if observed.is_some() && state.intervention_queue.len() >= MAX_INTERVENTIONS_PER_CHANNEL
            {
                let reason = EnqueueRefusalReason::RecoveryQueueFull;
                let _ = reply.send(EnqueueInterventionResult::refused(reason, Vec::new()));
                return state;
            }
            let previous_queue = state.intervention_queue.clone();
            let reserved_front = queued_head::holds_front(&state);
            let mut enqueue_result = enqueue_behind(
                &mut state.intervention_queue,
                intervention,
                state.active_user_message_id,
                Some((&persistence.provider, channel_id)),
                reserved_front,
                history,
            );
            if enqueue_result.enqueued
                && let Err(error) = persist_queue_or_restore(
                    &mut state,
                    channel_id,
                    &persistence,
                    previous_queue,
                    "enqueue",
                )
            {
                enqueue_result = EnqueueInterventionResult {
                    enqueued: false,
                    merged: false,
                    refusal_reason: None,
                    queue_exit_events: Vec::new(),
                    persistence_error: Some(error),
                };
            }
            let _ = reply.send(enqueue_result);
        }
        ChannelMailboxMsg::HasPendingSoftQueue { persistence, reply } => {
            state.last_persistence = Some(persistence.clone());
            let previous_len = state.intervention_queue.len();
            let previous_queue = state.intervention_queue.clone();
            let mut pending_result = has_soft_intervention(&mut state.intervention_queue);
            if state.intervention_queue.len() != previous_len
                && let Err(error) = persist_queue_or_restore(
                    &mut state,
                    channel_id,
                    &persistence,
                    previous_queue,
                    "has_pending_soft_queue",
                )
            {
                pending_result = HasPendingSoftQueueResult {
                    has_pending: state
                        .intervention_queue
                        .iter()
                        .any(|item| item.mode == InterventionMode::Soft),
                    queue_exit_events: Vec::new(),
                    persistence_error: Some(error),
                };
            }
            let _ = reply.send(pending_result);
        }
        ChannelMailboxMsg::DispatchDropped(lease) => {
            if state
                .pending_user_dispatch_lease
                .as_ref()
                .is_some_and(|saved| saved.ptr_eq(&lease))
            {
                state.wake_after_release(|state| {
                    dispatch_reservation::release_unclaimed(state, channel_id)
                });
            }
        }
        ChannelMailboxMsg::TakeNextSoft {
            on_drop,
            wake,
            persistence,
            primary_message_id,
            head_condition,
            reply,
        } => {
            state.last_persistence = Some(persistence.clone());
            if let Some(withheld) = queued_head::withhold_take(&mut state, channel_id, &persistence)
            {
                let _ = reply.send(withheld);
                return state;
            }
            let _ = clear_stale_pending_dispatch_reservation(&mut state, channel_id);
            if let Some(result) = reconcile_pending_dispatch_marker_before_take_next(
                &mut state,
                channel_id,
                &persistence,
            ) {
                let _ = reply.send(result);
                return state;
            }
            let selection_stale = match head_condition {
                TakeHeadCondition::Observed(expected) => {
                    state.intervention_queue.first().map(QueueIdentity::of) != expected
                }
                #[cfg(any(test, feature = "test-support"))]
                TakeHeadCondition::Unchecked => false,
            };
            if selection_stale {
                let _ = reply.send(TakeNextSoftResult::stale(&state.intervention_queue));
                return state;
            }
            let previous_queue = state.intervention_queue.clone();
            let next_result =
                dequeue_next_soft_intervention(&mut state.intervention_queue, primary_message_id);
            let queue_len_after = state.intervention_queue.len();
            let marker_error = if let Some(intervention) = next_result.intervention.as_ref() {
                save_channel_pending_dispatch_marker(
                    &persistence.provider,
                    &persistence.token_hash,
                    channel_id,
                    intervention,
                    persistence.dispatch_role_override,
                )
                .err()
            } else {
                None
            };
            let result = if let Some(error) = marker_error {
                state.intervention_queue = previous_queue;
                log_queue_persistence_rollback(
                    "take_next_soft_marker",
                    channel_id,
                    &persistence,
                    &error,
                );
                TakeNextSoftResult {
                    selection_stale: false,
                    intervention: None,
                    dispatch_lease: None,
                    has_more: state
                        .intervention_queue
                        .iter()
                        .any(|item| item.mode == InterventionMode::Soft),
                    queue_len_after: state.intervention_queue.len(),
                    queue_exit_events: Vec::new(),
                    persistence_error: Some(error),
                }
            } else if let Err(error) = persist_queue_or_restore(
                &mut state,
                channel_id,
                &persistence,
                previous_queue,
                "take_next_soft",
            ) {
                TakeNextSoftResult {
                    selection_stale: false,
                    intervention: None,
                    dispatch_lease: None,
                    has_more: state
                        .intervention_queue
                        .iter()
                        .any(|item| item.mode == InterventionMode::Soft),
                    queue_len_after: state.intervention_queue.len(),
                    queue_exit_events: Vec::new(),
                    persistence_error: Some(error),
                }
            } else {
                if let Some(head) = next_result.intervention.as_ref() {
                    let dispatch_lease = set_pending_user_dispatch(&mut state, head, on_drop, wake);
                    TakeNextSoftResult {
                        selection_stale: false,
                        intervention: next_result.intervention,
                        dispatch_lease: Some(dispatch_lease),
                        has_more: next_result.has_more,
                        queue_len_after,
                        queue_exit_events: next_result.queue_exit_events,
                        persistence_error: None,
                    }
                } else {
                    TakeNextSoftResult {
                        selection_stale: false,
                        intervention: next_result.intervention,
                        dispatch_lease: None,
                        has_more: next_result.has_more,
                        queue_len_after,
                        queue_exit_events: next_result.queue_exit_events,
                        persistence_error: None,
                    }
                }
            };
            let _ = reply.send(result);
        }
        ChannelMailboxMsg::RequeueFront {
            intervention,
            persistence,
            dispatch_lease,
            preserve_marker,
            reply,
        } => {
            let result = front_requeue::restore_dequeued(
                &mut state,
                channel_id,
                intervention,
                persistence,
                dispatch_lease,
                preserve_marker,
            );
            let _ = reply.send(result);
        }
        ChannelMailboxMsg::AbandonPendingDispatch {
            user_message_id,
            dispatch_lease,
            persistence,
            reply,
        } => {
            state.last_persistence = Some(persistence);
            let authorized = dispatch_lease.as_ref().is_none_or(|lease| {
                state.pending_user_dispatch == Some(user_message_id)
                    && state
                        .pending_user_dispatch_lease
                        .as_ref()
                        .is_some_and(|stored| std::ptr::eq(Arc::as_ptr(lease), stored.as_ptr()))
            });
            let released = authorized
                && state.wake_after_release(|state| {
                    abandon_pending_dispatch_reservation(
                        state,
                        channel_id,
                        user_message_id,
                        "abandon_pending_dispatch",
                    )
                    .is_ok()
                });
            let _ = reply.send(released);
        }
        ChannelMailboxMsg::CancelQueuedPrimaryMessage {
            target,
            persistence,
            reply,
        } => {
            state.last_persistence = Some(persistence.clone());
            let previous_queue = state.intervention_queue.clone();
            let mut cancel_result = match target {
                QueuedCancelTarget::FirstMatch(id) | QueuedCancelTarget::SingleSelection(id) => {
                    cancel_soft_intervention_by_primary_message_id(
                        &mut state.intervention_queue,
                        id,
                    )
                }
                QueuedCancelTarget::Origin(_) => CancelQueuedMessageResult::default(),
            };
            if cancel_result.removed.is_some() || !cancel_result.queue_exit_events.is_empty() {
                if let Err(error) = persist_queue_or_restore(
                    &mut state,
                    channel_id,
                    &persistence,
                    previous_queue,
                    "cancel_queued_primary_message",
                ) {
                    cancel_result = CancelQueuedMessageResult {
                        removed: None,
                        queue_exit_events: Vec::new(),
                        persistence_error: Some(error),
                    };
                }
            }
            let _ = reply.send(cancel_result);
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
                false,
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
        #[cfg(unix)]
        ChannelMailboxMsg::CaptureOwnQueue(request) => request.run(&mut state, channel_id),
        #[cfg(any(test, feature = "test-support"))]
        ChannelMailboxMsg::ReplaceQueue {
            queue,
            persistence,
            reply,
        } => {
            state.last_persistence = Some(persistence.clone());
            let previous_queue = state.intervention_queue.clone();
            state.intervention_queue = queue;
            let _ = persist_queue_or_restore(
                &mut state,
                channel_id,
                &persistence,
                previous_queue,
                "replace_queue",
            );
            let _ = reply.send(());
        }
        ChannelMailboxMsg::HydratePendingQueueFromDisk { persistence, reply } => {
            let result =
                hydrate_pending_queue_from_disk_if_present(&mut state, channel_id, &persistence);
            let _ = reply.send(result);
        }
        ChannelMailboxMsg::MergeRestoredQueueItems {
            items,
            persistence,
            reply,
        } => {
            let result = merge_restored_queue_items(&mut state, channel_id, items, persistence);
            let _ = reply.send(result);
        }
        ChannelMailboxMsg::MergeRestoredDispatchMarker {
            mut marker,
            persistence,
            reply,
        } => {
            state.last_persistence = Some(persistence.clone());
            let Some((current_marker, _)) = load_channel_pending_dispatch_marker(
                &persistence.provider,
                &persistence.token_hash,
                channel_id,
            ) else {
                let _ = reply.send(HydratePendingQueueResult {
                    absorbed: 0,
                    queue_len_after: state.intervention_queue.len(),
                    persistence_error: None,
                });
                return state;
            };
            if current_marker.message_id != marker.message_id {
                let _ = reply.send(HydratePendingQueueResult {
                    absorbed: 0,
                    queue_len_after: state.intervention_queue.len(),
                    persistence_error: None,
                });
                return state;
            }
            marker = current_marker;
            if state.pending_user_dispatch.is_some() {
                let _ = reply.send(HydratePendingQueueResult {
                    absorbed: 0,
                    queue_len_after: state.intervention_queue.len(),
                    persistence_error: None,
                });
                return state;
            }
            let absorbed = absorb_disk_queue(&mut state, channel_id, &persistence);
            if absorbed.persistence_error.is_some() {
                let _ = reply.send(absorbed);
                return state;
            }
            let result = merge_pending_dispatch_marker_into_state(
                &mut state,
                channel_id,
                marker,
                persistence,
                "merge_restored_dispatch_marker",
            );
            let _ = reply.send(result);
        }
        ChannelMailboxMsg::RestartDrain { persistence, reply } => {
            let _ = reply.send(dispatch_reservation::restart_drain_legacy(
                &mut state,
                channel_id,
                &persistence,
            ));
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
        #[cfg(any(test, feature = "test-support"))]
        ChannelMailboxMsg::AgeInboundWaitsForTest { age, reply } => {
            let ends_at = |window: Duration| Some(Instant::now() + window.saturating_sub(age));
            if state.pending_user_dispatch.is_some() {
                state.pending_user_dispatch_orphaned_at =
                    ends_at(PENDING_USER_DISPATCH_LEASE_ORPHAN_AFTER);
            }
            if state.inbound_stall_ends_at.is_some() {
                state.inbound_stall_ends_at = ends_at(inbound_order::INBOUND_ORDER_FAIL_OPEN_AFTER);
            }
            let _ = reply.send(());
        }
        #[cfg(any(test, feature = "test-support"))]
        ChannelMailboxMsg::AgeValveClearedDispatchForTest { age, reply } => {
            if let Some((message_id, _)) = state.recently_valve_cleared_dispatch {
                let left = VALVE_CLEARED_DISPATCH_MARKER_GRACE.saturating_sub(age);
                state.recently_valve_cleared_dispatch = Some((message_id, Instant::now() + left));
            }
            let _ = reply.send(());
        }
        msg @ ChannelMailboxMsg::CloseIfIdle { .. } => {
            registry_purge::answer_close_if_idle(&mut state, channel_id, msg)
        }
        ChannelMailboxMsg::Injection(msg) => injected_inputs::step(&mut state, channel_id, msg),
    }
    state
}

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
    use super::test_support::TEST_ENV_LOCK;
    pub(super) use super::test_support::make_intervention;
    use super::*;
    use std::path::{Path, PathBuf};
    use std::sync::MutexGuard;
    use std::sync::atomic::Ordering;
    use std::time::SystemTime;

    const AGENTDESK_ROOT_DIR_ENV: &str = "AGENTDESK_ROOT_DIR";

    struct EnvGuard;

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            unsafe { std::env::remove_var(AGENTDESK_ROOT_DIR_ENV) };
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

    fn marker_file_path(
        root: &Path,
        provider: &ProviderKind,
        token_hash: &str,
        channel_id: ChannelId,
    ) -> PathBuf {
        root.join("runtime")
            .join("discord_pending_queue")
            .join(provider.as_str())
            .join(token_hash)
            .join(format!("{}.dispatch", channel_id.get()))
    }

    fn make_intervention_with_sources(
        message_id: u64,
        source_ids: &[u64],
        text: &str,
        created_at: Instant,
    ) -> Intervention {
        Intervention {
            source_message_ids: source_ids.iter().copied().map(MessageId::new).collect(),
            source_message_queued_generations: Vec::new(),
            source_text_segments: Vec::new(),
            ..make_intervention(message_id, text, created_at)
        }
    }

    fn lock_test_env() -> MutexGuard<'static, ()> {
        TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn run_async<F: std::future::Future>(fut: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(fut)
    }

    #[test]
    fn try_start_turn_purges_prequeued_same_source_from_memory_and_disk() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
        let _env_guard = EnvGuard;

        run_async(async {
            let registry = ChannelMailboxRegistry::default();
            let channel_id = ChannelId::new(4_107_201);
            let handle = registry.handle(channel_id);
            let provider = ProviderKind::Claude;
            let token_hash = "try_start_active_source_purge";
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            let message_id = MessageId::new(4_107_202);

            let enqueue = handle
                .enqueue(
                    make_intervention(message_id.get(), "catch-up copy", Instant::now()),
                    persistence.clone(),
                )
                .await;
            assert!(enqueue.enqueued);

            let started = handle
                .try_start_turn_kinded_with_persistence(
                    Arc::new(CancelToken::new()),
                    UserId::new(4_107),
                    message_id,
                    ActiveTurnKind::UserOrAgent,
                    TurnAdmissionOrder::Immediate,
                    persistence.clone(),
                )
                .await;

            assert!(
                started.started,
                "live try_start_turn must win the idle slot"
            );
            assert_eq!(started.queue_exit_events.len(), 1);
            assert_eq!(
                started.queue_exit_events[0].intervention.source_message_ids,
                vec![message_id],
            );
            assert!(
                handle.snapshot().await.intervention_queue.is_empty(),
                "active source must not remain queued in memory"
            );
            assert!(
                load_channel_pending_queue(&provider, token_hash, channel_id)
                    .0
                    .is_empty(),
                "active source must not remain queued on disk"
            );
        });
    }

    #[test]
    fn try_start_turn_strips_active_source_from_merged_tail() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
        let _env_guard = EnvGuard;

        run_async(async {
            let registry = ChannelMailboxRegistry::default();
            let channel_id = ChannelId::new(4_107_211);
            let handle = registry.handle(channel_id);
            let provider = ProviderKind::Claude;
            let token_hash = "try_start_active_source_strip_tail";
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            let active_id = MessageId::new(4_107_212);
            let tail_id = MessageId::new(4_107_213);

            let enqueue = handle
                .enqueue(
                    make_intervention_with_sources(
                        tail_id.get(),
                        &[active_id.get(), tail_id.get()],
                        "active copy\ntail copy",
                        Instant::now(),
                    ),
                    persistence.clone(),
                )
                .await;
            assert!(enqueue.enqueued);

            let started = handle
                .try_start_turn_kinded_with_persistence(
                    Arc::new(CancelToken::new()),
                    UserId::new(4_107),
                    active_id,
                    ActiveTurnKind::UserOrAgent,
                    TurnAdmissionOrder::Immediate,
                    persistence.clone(),
                )
                .await;

            assert!(started.started);
            assert_eq!(started.queue_exit_events.len(), 1);
            assert_eq!(
                started.queue_exit_events[0].intervention.source_message_ids,
                vec![active_id],
                "queue-exit feedback is scoped to the active source only"
            );
            let snapshot = handle.snapshot().await;
            assert_eq!(snapshot.intervention_queue.len(), 1);
            assert_eq!(
                snapshot.intervention_queue[0].source_message_ids,
                vec![tail_id],
                "merged tail must remain queued without the active source id"
            );
            assert_eq!(snapshot.intervention_queue[0].message_id, tail_id);
            assert_eq!(
                snapshot.intervention_queue[0].text, "tail copy",
                "merged tail text must not retain the active source body"
            );
            assert!(
                !snapshot.intervention_queue[0].text.contains("active copy"),
                "active source body must be stripped from the queued tail text"
            );

            let (persisted, _) = load_channel_pending_queue(&provider, token_hash, channel_id);
            assert_eq!(persisted.len(), 1);
            assert_eq!(persisted[0].source_message_ids, vec![tail_id]);
            assert_eq!(persisted[0].text, "tail copy");
        });
    }

    const PAST_STALL_WINDOW: Duration =
        Duration::from_secs(INBOUND_ORDER_FAIL_OPEN_AFTER.as_secs() + 1);

    fn locked_root() -> (MutexGuard<'static, ()>, tempfile::TempDir, EnvGuard) {
        let lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
        (lock, tmp, EnvGuard)
    }

    struct OrderFixture {
        _registry: ChannelMailboxRegistry,
        handle: ChannelMailboxHandle,
        persistence: QueuePersistenceContext,
        owner: UserId,
    }

    impl OrderFixture {
        fn new(channel_id: u64, token_hash: &str) -> Self {
            let registry = ChannelMailboxRegistry::default();
            Self {
                handle: registry.handle(ChannelId::new(channel_id)),
                _registry: registry,
                persistence: QueuePersistenceContext::new(&ProviderKind::Claude, token_hash, None),
                owner: UserId::new(5_937),
            }
        }

        async fn enqueue(&self, message_id: MessageId) {
            let text = format!("queued {}", message_id.get());
            let queued = make_intervention(message_id.get(), &text, Instant::now());
            let result = self.handle.enqueue(queued, self.persistence.clone()).await;
            assert!(result.enqueued, "the ordering assertions need this queued");
        }

        async fn claim(&self, message_id: MessageId) -> bool {
            self.claim_ordered(message_id, TurnAdmissionOrder::BehindQueue)
                .await
        }

        async fn claim_ordered(&self, message_id: MessageId, order: TurnAdmissionOrder) -> bool {
            self.handle
                .try_start_turn_kinded_with_persistence(
                    Arc::new(CancelToken::new()),
                    self.owner,
                    message_id,
                    ActiveTurnKind::UserOrAgent,
                    order,
                    self.persistence.clone(),
                )
                .await
                .started
        }

        async fn drain_one(&self) -> MessageId {
            let taken = self.handle.take_next_soft(self.persistence.clone()).await;
            let head = taken.intervention.expect("queued head must be promotable");
            let _lease = taken.dispatch_lease;
            assert!(self.claim(head.message_id).await, "the head IS the drain");
            head.message_id
        }

        async fn queue_len(&self) -> usize {
            self.handle.snapshot().await.intervention_queue.len()
        }

        async fn reservation(&self) -> Option<MessageId> {
            self.handle.snapshot().await.pending_user_dispatch
        }
    }

    #[test]
    fn claimed_merged_head_is_not_restored_by_an_unrelated_enqueue() {
        let (_lock, _tmp, _env_guard) = locked_root();
        run_async(async {
            let channel = ChannelId::new(8_997_101);
            let f = OrderFixture::new(channel.get(), "claimed-merged");
            for id in [101, 102] {
                let mut item = make_intervention(id, &format!("input {id}"), Instant::now());
                item.merge_consecutive = true;
                assert!(f.handle.enqueue(item, f.persistence.clone()).await.enqueued);
            }
            let taken = f.handle.take_next_soft(f.persistence.clone()).await;
            let head = taken.intervention.unwrap();
            let _lease = taken.dispatch_lease.unwrap();
            assert_eq!(head.message_id, MessageId::new(102));
            assert_eq!(
                head.source_message_ids,
                [MessageId::new(101), MessageId::new(102)]
            );
            ChannelMailboxRegistry::fail_next_marker_settle(channel);
            assert!(f.claim(head.message_id).await);
            f.enqueue(MessageId::new(103)).await;

            let (disk, _) = load_channel_pending_queue_checked(
                &f.persistence.provider,
                &f.persistence.token_hash,
                channel,
            )
            .unwrap();
            let ids: Vec<_> = disk.iter().map(|item| item.message_id.get()).collect();
            assert_eq!(ids, [103]);
        });
    }

    #[test]
    fn cancelled_return_is_not_recovered_from_a_failed_marker_removal() {
        let (_lock, _tmp, _env_guard) = locked_root();
        run_async(async {
            let channel = ChannelId::new(8_997_201);
            let f = OrderFixture::new(channel.get(), "cancelled-return");
            let id = MessageId::new(201);
            f.enqueue(id).await;
            let taken = f.handle.take_next_soft(f.persistence.clone()).await;
            let lease = taken.dispatch_lease.unwrap();
            ChannelMailboxRegistry::fail_next_marker_settle(channel);
            let returned = f
                .handle
                .restore_dequeued_head(
                    taken.intervention.unwrap(),
                    f.persistence.clone(),
                    lease.clone(),
                )
                .await;
            assert!(returned.enqueued && returned.persistence_error.is_none());
            drop(lease);
            let cancelled = f
                .handle
                .cancel_queued_primary_message(
                    QueuedCancelTarget::SingleSelection(id),
                    f.persistence.clone(),
                )
                .await;
            assert!(cancelled.removed.is_some() && cancelled.persistence_error.is_none());
            let (disk, _) = load_channel_pending_queue_checked(
                &f.persistence.provider,
                &f.persistence.token_hash,
                channel,
            )
            .unwrap();
            assert!(disk.is_empty());

            let again = f.handle.take_next_soft(f.persistence).await;
            assert!(again.persistence_error.is_none());
            assert!(again.intervention.is_none());
        });
    }

    #[test]
    fn consecutive_inbound_messages_reach_the_agent_in_fire_order() {
        let (_lock, _tmp, _env_guard) = locked_root();
        run_async(async {
            let f = OrderFixture::new(5_937_101, "inbound_order_fire_order");
            let alpha = MessageId::new(5_937_201);
            let bravo = MessageId::new(5_937_202);
            let charlie = MessageId::new(5_937_203);

            assert!(
                f.claim(alpha).await,
                "an idle slot and an empty queue admit"
            );
            assert!(
                !f.claim(bravo).await,
                "BRAVO arrives while ALPHA holds the slot"
            );
            f.enqueue(bravo).await;
            f.handle.finish_turn(f.persistence.clone()).await;
            assert!(!f.claim(charlie).await, "CHARLIE must not overtake BRAVO");
            f.enqueue(charlie).await;

            let mut delivered = vec![alpha];
            for _ in 0..2 {
                delivered.push(f.drain_one().await);
                f.handle.finish_turn(f.persistence.clone()).await;
            }
            assert_eq!(delivered, vec![alpha, bravo, charlie], "fire order wins");
            assert_eq!(
                f.queue_len().await,
                0,
                "each message delivered exactly once"
            );
        });
    }

    #[test]
    fn dequeued_head_claims_the_slot_while_later_arrivals_wait() {
        let (_lock, _tmp, _env_guard) = locked_root();
        run_async(async {
            let f = OrderFixture::new(5_937_111, "inbound_order_head_exempt");
            let head = MessageId::new(5_937_211);
            let latecomer = MessageId::new(5_937_212);
            f.enqueue(head).await;

            let taken = f.handle.take_next_soft(f.persistence.clone()).await;
            let _lease = taken.dispatch_lease;
            assert_eq!(f.reservation().await, Some(head), "the head is promoted");
            assert_eq!(
                f.queue_len().await,
                0,
                "the dequeue-to-claim window empties it"
            );

            assert!(
                !f.claim(latecomer).await,
                "an arrival waits behind the head"
            );
            assert!(f.claim(head).await, "the promoted head must claim the slot");
        });
    }

    #[test]
    fn aged_backlog_does_not_overtake_while_the_drain_progresses() {
        let (_lock, _tmp, _env_guard) = locked_root();
        run_async(async {
            let f = OrderFixture::new(5_937_121, "inbound_order_aged_backlog");
            let aged = MessageId::new(5_937_221);
            let arrival = MessageId::new(5_937_222);
            let long_waited = Instant::now()
                .checked_sub(PAST_STALL_WINDOW)
                .expect("test clock must reach past the fail-open window");
            f.handle
                .replace_queue(
                    vec![make_intervention(aged.get(), "aged", long_waited)],
                    f.persistence.clone(),
                )
                .await;

            assert!(!f.claim(arrival).await, "message age is not drain stall");
            assert_eq!(f.drain_one().await, aged, "the aged message goes first");
        });
    }

    #[test]
    fn immediate_claim_preserves_a_foreign_pending_dispatch_reservation() {
        let (_lock, _tmp, _env_guard) = locked_root();
        run_async(async {
            let f = OrderFixture::new(5_937_141, "inbound_order_foreign_reservation");
            let head = MessageId::new(5_937_241);
            let healer = MessageId::new(5_937_242);
            let latecomer = MessageId::new(5_937_243);
            f.enqueue(head).await;

            let taken = f.handle.take_next_soft(f.persistence.clone()).await;
            let _lease = taken.dispatch_lease;
            assert_eq!(f.reservation().await, Some(head), "the head is promoted");
            assert!(
                f.claim_ordered(healer, TurnAdmissionOrder::Immediate).await,
                "an immediate claim still takes an idle slot"
            );
            f.handle.finish_turn(f.persistence.clone()).await;

            assert_eq!(f.reservation().await, Some(head), "reservation survives");
            assert!(!f.claim(latecomer).await, "the head still owns the slot");
            assert!(f.claim(head).await, "the promoted head must still claim");
        });
    }

    #[test]
    fn immediate_admission_still_takes_an_idle_slot_ahead_of_the_queue() {
        let (_lock, _tmp, _env_guard) = locked_root();
        run_async(async {
            let f = OrderFixture::new(5_937_131, "inbound_order_immediate");
            f.enqueue(MessageId::new(5_937_231)).await;
            let healer = MessageId::new(5_937_232);
            assert!(
                f.claim_ordered(healer, TurnAdmissionOrder::Immediate).await,
                "immediate admission is unchanged by the inbound order gate"
            );
        });
    }

    #[test]
    fn a_restored_dequeued_head_discounts_the_inbound_stall_window() {
        let (_lock, _tmp, _env_guard) = locked_root();
        run_async(async {
            let f = OrderFixture::new(5_937_151, "inbound_order_restore_discount");
            let head = MessageId::new(5_937_251);
            let arrival = MessageId::new(5_937_252);
            let latecomer = MessageId::new(5_937_253);
            f.enqueue(head).await;

            let taken = f.handle.take_next_soft(f.persistence.clone()).await;
            let promoted = taken.intervention.expect("head must be promotable");
            let lease = taken.dispatch_lease.expect("promotion holds a lease");
            assert!(!f.claim(arrival).await, "the arrival arms the stall clock");
            f.handle.age_inbound_waits_for_test(PAST_STALL_WINDOW).await;

            let restored = f
                .handle
                .restore_dequeued_head(promoted, f.persistence.clone(), lease)
                .await;
            assert!(restored.enqueued, "the deferred head returns to the front");
            assert_eq!(f.reservation().await, None, "the restore frees the slot");

            assert!(
                !f.claim(latecomer).await,
                "the deferred window is discounted"
            );
            assert_eq!(
                f.drain_one().await,
                head,
                "the head is still delivered first"
            );
        });
    }

    #[test]
    fn a_reservation_nobody_restores_still_fails_open_after_the_window() {
        let (_lock, _tmp, _env_guard) = locked_root();
        run_async(async {
            let f = OrderFixture::new(5_937_161, "inbound_order_wedge_fail_open");
            let head = MessageId::new(5_937_261);
            let arrival = MessageId::new(5_937_262);
            let latecomer = MessageId::new(5_937_263);
            f.enqueue(head).await;

            let taken = f.handle.take_next_soft(f.persistence.clone()).await;
            let _lease = taken.dispatch_lease.expect("promotion holds a lease");
            assert!(!f.claim(arrival).await, "the arrival arms the stall clock");
            f.handle.age_inbound_waits_for_test(PAST_STALL_WINDOW).await;

            assert!(
                f.claim(latecomer).await,
                "a dead head must not wedge the channel"
            );
            assert_eq!(
                f.reservation().await,
                None,
                "failing open retires the wedge"
            );
        });
    }

    #[test]
    fn a_cleared_turn_that_held_the_slot_discounts_the_window_it_occupied() {
        let (_lock, _tmp, _env_guard) = locked_root();
        run_async(async {
            let token_hash = "inbound_order_clear_discount";
            let channel_id = ChannelId::new(5_937_171);
            let f = OrderFixture::new(channel_id.get(), token_hash);
            let arrival = MessageId::new(5_937_272);
            let holder = MessageId::new(5_937_273);
            let latecomer = MessageId::new(5_937_274);
            f.enqueue(MessageId::new(5_937_271)).await;
            assert!(!f.claim(arrival).await, "the arrival arms the stall clock");
            assert!(
                f.claim_ordered(holder, TurnAdmissionOrder::Immediate).await,
                "a recovery turn takes the idle slot"
            );
            f.handle.age_active_turn_for_test(PAST_STALL_WINDOW).await;
            f.handle.age_inbound_waits_for_test(PAST_STALL_WINDOW).await;

            pending_queue_persistence::save_fault::fail_next(channel_id);
            let cleared = f.handle.clear(f.persistence.clone()).await;

            assert_eq!(cleared.persistence.retried, ["queue_publish"]);
            assert!(cleared.persistence.failed.is_empty());
            assert!(
                cleared.removed_token.is_some(),
                "the anchor is released anyway"
            );
            assert_eq!(
                cleared.discarded_message_ids,
                [holder, MessageId::new(5_937_271), MessageId::new(5_937_271)],
                "the released turn and the queued input are discarded"
            );
            assert_eq!(f.queue_len().await, 0, "a failed write restores nothing");
            assert!(
                f.claim(latecomer).await,
                "nothing queued is left ahead of it"
            );
        });
    }

    #[test]
    fn legacy_multiline_merged_row_strip_keeps_body_lines_in_head_segment() {
        let head_id = MessageId::new(4_107_214);
        let tail_id = MessageId::new(4_107_215);
        let legacy_text = "l1\nl2\nb";
        let mut intervention = make_intervention_with_sources(
            tail_id.get(),
            &[head_id.get(), tail_id.get()],
            legacy_text,
            Instant::now(),
        );

        let segments = intervention.source_text_segments();
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].message_id, head_id);
        assert_eq!(segments[0].text.as_str(), legacy_text);
        assert_eq!(segments[1].message_id, tail_id);
        assert_eq!(segments[1].text.as_str(), "");

        strip_source_message_id_from_intervention(&mut intervention, tail_id);

        assert_eq!(intervention.source_message_ids, vec![head_id]);
        assert_eq!(intervention.text, legacy_text);
        assert!(
            intervention.text.contains("l2"),
            "legacy fallback must not drop a body line when stripping a tail source"
        );
        assert!(
            intervention.text.contains("b"),
            "ambiguous legacy text stays lossless by remaining on the head source"
        );
    }

    #[test]
    fn remove_channel_pending_queue_files_all_tokens_only_removes_target_channel() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
        let _env_guard = EnvGuard;

        let provider = ProviderKind::Claude;
        let channel_id = ChannelId::new(2708);
        let other_channel_id = ChannelId::new(2709);
        let first = queue_file_path(tmp.path(), &provider, "token-a", channel_id);
        let second = queue_file_path(tmp.path(), &provider, "token-b", channel_id);
        let first_dispatch = marker_file_path(tmp.path(), &provider, "token-a", channel_id);
        let other = queue_file_path(tmp.path(), &provider, "token-a", other_channel_id);
        for path in [&first, &second, &first_dispatch, &other] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "[]").unwrap();
        }

        let removed = remove_channel_pending_queue_files_all_tokens(&provider, channel_id);

        assert_eq!(removed, 3);
        assert!(!first.exists());
        assert!(!second.exists());
        assert!(!first_dispatch.exists());
        assert!(other.exists());
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn hydrate_from_disk_does_not_reinsert_after_actor_dequeue_removed_file() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
        let _env_guard = EnvGuard;

        let provider = ProviderKind::Claude;
        let token_hash = "mailbox-hydrate-after-dequeue";
        let channel_id = ChannelId::new(45);
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(channel_id);
        let persistence = QueuePersistenceContext::new(&provider, token_hash, None);

        handle
            .replace_queue(
                vec![make_intervention(10, "already-processed", Instant::now())],
                persistence.clone(),
            )
            .await;
        let path = queue_file_path(tmp.path(), &provider, token_hash, channel_id);
        assert!(path.exists(), "queue file must exist before dequeue");

        let taken = handle.take_next_soft(persistence.clone()).await;
        assert_eq!(
            taken.intervention.as_ref().map(|item| item.message_id),
            Some(MessageId::new(10))
        );
        assert_eq!(taken.queue_len_after, 0);
        assert!(
            !path.exists(),
            "actor dequeue must remove the disk file once the queue is empty"
        );

        let hydrate = handle.hydrate_pending_queue_from_disk(persistence).await;
        assert_eq!(
            hydrate.absorbed, 0,
            "#1683: actor-local disk hydrate must see the removed file, not reinsert a stale pre-dequeue snapshot"
        );
        assert_eq!(hydrate.queue_len_after, 0);
        assert!(handle.snapshot().await.intervention_queue.is_empty());
    }

    #[test]
    fn merge_restored_items_preserves_concurrent_live_enqueue() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
        let _env_guard = EnvGuard;

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "merge-restored-preserves-live";
            let channel_id = ChannelId::new(3864001);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            let a = [make_intervention(100, "restored", Instant::now())];
            save_channel_queue(&provider, token_hash, channel_id, &a, None).unwrap();

            let live = handle
                .enqueue(
                    make_intervention(200, "live-during-reconcile", Instant::now()),
                    persistence.clone(),
                )
                .await;
            assert!(live.enqueued, "live reconcile-window enqueue must succeed");

            let result = handle
                .merge_restored_queue_items(a.to_vec(), persistence.clone())
                .await;
            assert_eq!(result.absorbed, 0, "the Enqueue absorbed restored A");
            assert_eq!(result.queue_len_after, 2);
            assert!(result.persistence_error.is_none());

            let queue = handle.snapshot().await.intervention_queue;
            let ids: Vec<u64> = queue.iter().map(|i| i.message_id.get()).collect();
            assert_eq!(
                ids,
                vec![100, 200],
                "merge must keep the live enqueue and front-insert the restored item"
            );

            let (disk, _override) = load_channel_pending_queue(&provider, token_hash, channel_id);
            let disk_ids: Vec<u64> = disk.iter().map(|i| i.message_id.get()).collect();
            assert_eq!(
                disk_ids,
                vec![100, 200],
                "both the restored and the live item must be durably persisted"
            );
        });
    }

    #[test]
    fn merge_restored_items_front_inserts_in_order_ahead_of_live() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
        let _env_guard = EnvGuard;

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "merge-restored-order";
            let channel_id = ChannelId::new(3864002);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            let restored = vec![
                make_intervention(100, "restored-older", Instant::now()),
                make_intervention(200, "restored-newer", Instant::now()),
            ];
            save_channel_queue(&provider, token_hash, channel_id, &restored, None).unwrap();
            handle
                .enqueue(
                    make_intervention(300, "live", Instant::now()),
                    persistence.clone(),
                )
                .await;
            let result = handle
                .merge_restored_queue_items(restored, persistence.clone())
                .await;
            assert_eq!(result.absorbed, 0, "the Enqueue absorbed both first");
            let ids: Vec<u64> = handle
                .snapshot()
                .await
                .intervention_queue
                .iter()
                .map(|i| i.message_id.get())
                .collect();
            assert_eq!(
                ids,
                vec![100, 200, 300],
                "restored items keep order and sit ahead of the live item"
            );
        });
    }

    #[test]
    fn merge_restored_items_skips_overlapping_source_ids() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
        let _env_guard = EnvGuard;

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "merge-restored-dedup";
            let channel_id = ChannelId::new(3864003);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);

            handle
                .replace_queue(
                    vec![make_intervention_with_sources(
                        300,
                        &[300, 301],
                        "live-merged",
                        Instant::now(),
                    )],
                    persistence.clone(),
                )
                .await;

            let result = handle
                .merge_restored_queue_items(
                    vec![make_intervention_with_sources(
                        301,
                        &[301],
                        "restored-duplicate",
                        Instant::now(),
                    )],
                    persistence.clone(),
                )
                .await;
            assert_eq!(
                result.absorbed, 0,
                "restored item fully covered by a live item's source ids must be skipped"
            );
            let queue = handle.snapshot().await.intervention_queue;
            assert_eq!(queue.len(), 1, "no duplicate must be inserted");
            assert_eq!(queue[0].message_id.get(), 300);
        });
    }

    #[test]
    fn merge_restored_items_strips_known_source_from_partial_overlap() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
        let _env_guard = EnvGuard;

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "merge-restored-partial-dedup";
            let channel_id = ChannelId::new(3864005);
            let source_a = MessageId::new(3864006);
            let source_b = MessageId::new(3864007);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);

            handle
                .replace_queue(
                    vec![make_intervention(
                        source_a.get(),
                        "standalone-a",
                        Instant::now(),
                    )],
                    persistence.clone(),
                )
                .await;

            let restored = make_intervention_with_sources(
                source_b.get(),
                &[source_a.get(), source_b.get()],
                "restored-a\nrestored-b",
                Instant::now(),
            );
            let mut disk = handle.snapshot().await.intervention_queue;
            disk.push(restored.clone());
            save_channel_queue(&provider, token_hash, channel_id, &disk, None).unwrap();
            let result = handle
                .merge_restored_queue_items(vec![restored], persistence.clone())
                .await;

            assert_eq!(result.absorbed, 1);
            assert_eq!(result.queue_len_after, 2);
            let queue = handle.snapshot().await.intervention_queue;
            assert_eq!(queue.len(), 2);
            assert_eq!(queue[0].source_message_ids, vec![source_b]);
            assert_eq!(queue[0].message_id, source_b);
            assert_eq!(queue[0].text, "restored-b");
            assert!(
                !queue[0].text.contains("restored-a"),
                "known source A must be stripped from the restored merged item"
            );
            assert_eq!(queue[1].source_message_ids, vec![source_a]);
            assert_eq!(queue[1].text, "standalone-a");

            let (disk, _) = load_channel_pending_queue(&provider, token_hash, channel_id);
            assert_eq!(disk.len(), 2);
            assert_eq!(disk[0].source_message_ids, vec![source_b]);
            assert_eq!(disk[0].text, "restored-b");
            assert_eq!(disk[1].source_message_ids, vec![source_a]);
        });
    }

    #[cfg(unix)]
    #[test]
    fn merge_restored_items_persist_failure_rolls_back_and_keeps_live() {
        use std::os::unix::fs::PermissionsExt;
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };
        let _env_guard = EnvGuard;

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "merge-restored-persist-fail";
            let channel_id = ChannelId::new(3864004);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);

            let live = handle
                .enqueue(
                    make_intervention(200, "live", Instant::now()),
                    persistence.clone(),
                )
                .await;
            assert!(live.enqueued);
            let restored = make_intervention(100, "restored", Instant::now());
            let live_b = make_intervention(200, "live", Instant::now());
            let disk = [restored.clone(), live_b];
            save_channel_queue(&provider, token_hash, channel_id, &disk, None).unwrap();
            let path = queue_file_path(tmp.path(), &provider, token_hash, channel_id);
            assert!(path.exists());
            let dir = path.parent().unwrap().to_path_buf();

            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
            let result = handle
                .merge_restored_queue_items(vec![restored], persistence.clone())
                .await;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();

            assert!(
                result.persistence_error.is_some(),
                "merge persist failure must be surfaced"
            );
            assert_eq!(result.absorbed, 0, "rolled back → nothing absorbed");

            let ids: Vec<u64> = handle
                .snapshot()
                .await
                .intervention_queue
                .iter()
                .map(|i| i.message_id.get())
                .collect();
            assert_eq!(ids, vec![200], "rollback keeps the live enqueue");

            let (disk, _override) = load_channel_pending_queue(&provider, token_hash, channel_id);
            let disk_ids: Vec<u64> = disk.iter().map(|i| i.message_id.get()).collect();
            assert_eq!(disk_ids, [100, 200], "live enqueue stays durably persisted");
        });
    }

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

        let winner_count = [&res_a, &res_b]
            .iter()
            .filter(|r| !r.already_stopping)
            .count();
        assert_eq!(
            winner_count, 1,
            "exactly one canceller can win the actor's serialized flip"
        );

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

    #[tokio::test]
    async fn cancel_if_user_message_rejects_unrelated_active_turn() {
        let channel_id = ChannelId::new(2374005);
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(channel_id);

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

#[cfg(test)]
mod active_turn_kind_tests {
    use super::test_support::{AGENTDESK_ROOT_DIR_ENV, lock_test_env};
    use super::*;
    use std::sync::atomic::Ordering;

    struct EnvGuard;
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            unsafe { std::env::remove_var(AGENTDESK_ROOT_DIR_ENV) };
        }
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

    fn test_intervention(message_id: u64) -> Intervention {
        Intervention {
            author_id: UserId::new(1),
            author_is_bot: false,
            message_id: MessageId::new(message_id),
            queued_generation: crate::services::discord::runtime_store::process_generation(),
            source_message_ids: vec![MessageId::new(message_id)],
            source_message_queued_generations: Vec::new(),
            source_text_segments: Vec::new(),
            text: format!("msg-{message_id}"),
            mode: InterventionMode::Soft,
            created_at: Instant::now(),
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: false,
            pending_uploads: Vec::new(),
        }
    }

    fn test_persistence() -> QueuePersistenceContext {
        QueuePersistenceContext::new(&ProviderKind::Claude, "background-supersede-test", None)
    }

    #[tokio::test]
    async fn cancel_active_background_turn_if_current_cancels_only_background() {
        let registry = ChannelMailboxRegistry::default();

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

        let idle = registry.handle(ChannelId::new(3_167_103));
        assert!(
            !idle.cancel_active_background_turn_if_current().await,
            "an idle slot is a no-op (returns false)"
        );
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn background_start_yields_to_queued_backlog() {
        let _lock = lock_test_env();
        let _env_guard = EnvGuard;
        let tmp = tempfile::tempdir().unwrap();
        unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };

        let registry = ChannelMailboxRegistry::default();

        let empty = registry.handle(ChannelId::new(3_167_201));
        assert!(
            empty
                .try_start_turn_kinded(
                    Arc::new(CancelToken::new()),
                    UserId::new(1),
                    MessageId::new(11),
                    ActiveTurnKind::Background,
                )
                .await,
            "with an empty queue a Background turn may start"
        );

        let backlog = registry.handle(ChannelId::new(3_167_202));
        let enqueued = backlog
            .enqueue(test_intervention(101), test_persistence())
            .await;
        assert!(enqueued.enqueued, "fixture intervention must enqueue");
        assert!(
            !backlog
                .try_start_turn_kinded(
                    Arc::new(CancelToken::new()),
                    UserId::new(2),
                    MessageId::new(22),
                    ActiveTurnKind::Background,
                )
                .await,
            "a Background turn must NOT acquire the slot ahead of a queued backlog"
        );
        assert!(
            !backlog.has_active_turn().await.unwrap(),
            "the slot must stay free so the kickoff can drain the queued user"
        );

        let user = registry.handle(ChannelId::new(3_167_203));
        let enqueued = user
            .enqueue(test_intervention(201), test_persistence())
            .await;
        assert!(enqueued.enqueued);
        assert!(
            user.try_start_turn(
                Arc::new(CancelToken::new()),
                UserId::new(3),
                MessageId::new(33)
            )
            .await,
            "a real user/agent turn must still start even with a queued backlog"
        );
        assert!(user.has_active_turn().await.unwrap());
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

        assert!(
            bg.cancel_active_background_turn_if_current().await,
            "first supersede performs a NEW cancel and returns true"
        );
        assert!(bg_token.cancelled.load(Ordering::Relaxed));

        assert!(
            !bg.cancel_active_background_turn_if_current().await,
            "#3167 BLOCKER-1: an already-cancelling background slot returns false (no hot-loop)"
        );
        assert!(
            !bg.cancel_active_background_turn_if_current().await,
            "repeated supersede of an already-cancelling slot stays false"
        );
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn background_yields_during_dequeue_to_claim_window() {
        let _lock = lock_test_env();
        let _env_guard = EnvGuard;
        let tmp = tempfile::tempdir().unwrap();
        unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };

        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(ChannelId::new(3_167_401));

        assert!(
            handle
                .enqueue(test_intervention(101), test_persistence())
                .await
                .enqueued
        );
        let taken = handle.take_next_soft(test_persistence()).await;
        assert!(
            taken.intervention.is_some(),
            "the queued head must be dequeued for dispatch"
        );
        assert_eq!(
            taken.queue_len_after, 0,
            "the queue is EMPTY after the dequeue — only the reservation guards the window"
        );

        assert!(
            !handle
                .try_start_turn_kinded(
                    Arc::new(CancelToken::new()),
                    UserId::new(2),
                    MessageId::new(22),
                    ActiveTurnKind::Background,
                )
                .await,
            "Background must yield during the dequeue→claim window (reservation held, queue empty)"
        );
        assert!(
            !handle.has_active_turn().await.unwrap(),
            "the slot must stay free so the dequeued user can claim it"
        );

        assert!(
            handle
                .try_start_turn(
                    Arc::new(CancelToken::new()),
                    UserId::new(2),
                    MessageId::new(101)
                )
                .await,
            "the dequeued UserOrAgent turn claims the slot"
        );
        let _ = handle.hard_stop().await;
        assert!(
            handle
                .try_start_turn_kinded(
                    Arc::new(CancelToken::new()),
                    UserId::new(3),
                    MessageId::new(33),
                    ActiveTurnKind::Background,
                )
                .await,
            "after the user claim cleared the reservation, Background may start again"
        );
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn requeue_of_reserved_head_clears_reservation() {
        let _lock = lock_test_env();
        let _env_guard = EnvGuard;
        let tmp = tempfile::tempdir().unwrap();
        unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };

        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(ChannelId::new(3_167_403));

        let intervention = test_intervention(301);
        assert!(
            handle
                .enqueue(intervention.clone(), test_persistence())
                .await
                .enqueued
        );
        let taken = handle.take_next_soft(test_persistence()).await;
        assert!(taken.intervention.is_some());
        assert_eq!(taken.queue_len_after, 0);

        handle.requeue_front(intervention, test_persistence()).await;
        assert!(
            !handle
                .try_start_turn_kinded(
                    Arc::new(CancelToken::new()),
                    UserId::new(4),
                    MessageId::new(44),
                    ActiveTurnKind::Background,
                )
                .await,
            "Background still yields — now because the queue is non-empty, not the reservation"
        );
        assert!(!handle.has_active_turn().await.unwrap());
    }

    #[test]
    fn queued_user_message_survives_loop_injection_preemption() {
        let _lock = lock_test_env();
        let _env_guard = EnvGuard;
        let tmp = tempfile::tempdir().unwrap();
        unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, tmp.path().to_str().unwrap()) };

        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let registry = ChannelMailboxRegistry::default();
                let handle = registry.handle(ChannelId::new(3_903_001));

                let loop_token = Arc::new(CancelToken::new());
                assert!(
                    handle
                        .try_start_turn_kinded(
                            loop_token.clone(),
                            UserId::new(1),
                            MessageId::new(7_001),
                            ActiveTurnKind::Background,
                        )
                        .await,
                    "the /loop injection claims the idle slot as a Background turn"
                );

                let user_msg = test_intervention(7_100);
                assert!(
                    handle
                        .enqueue(user_msg.clone(), test_persistence())
                        .await
                        .enqueued,
                    "the genuine user message is queued behind the injection"
                );

                assert!(
                    handle.has_active_turn().await.unwrap(),
                    "the Background injection holds the slot for has_active_turn — old guard skipped the drain"
                );
                assert!(
                    !handle.has_blocking_active_turn().await.unwrap(),
                    "#3903: a Background injection is non-blocking, so the new guard schedules the rescue drain"
                );

                assert!(
                    handle.cancel_active_background_turn_if_current().await,
                    "the drain cancels ONLY the Background injection to free the slot for the user"
                );
                let finish = handle.finish_turn(test_persistence()).await;
                assert!(
                    finish.has_pending,
                    "the queued user message is still pending after the injection finalizes"
                );
                assert!(!handle.has_active_turn().await.unwrap(), "the slot is now free");

                let taken = handle.take_next_soft(test_persistence()).await;
                let dequeued = taken.intervention.expect(
                    "the queued user message must be dequeued after the injection completes",
                );
                assert_eq!(
                    dequeued.message_id,
                    MessageId::new(7_100),
                    "the genuine user message is the one delivered — not lost"
                );
                assert_eq!(
                    taken.queue_len_after, 0,
                    "no duplicate copy is left in the queue"
                );
                assert!(
                    handle
                        .try_start_turn(
                            Arc::new(CancelToken::new()),
                            UserId::new(2),
                            MessageId::new(7_100),
                        )
                        .await,
                    "the dispatched user turn claims the slot and clears the dequeue reservation"
                );

                let finish = handle.finish_turn(test_persistence()).await;
                assert!(
                    !finish.has_pending,
                    "the user message was delivered exactly once — the queue is drained"
                );
                let drained = handle.take_next_soft(test_persistence()).await;
                assert!(
                    drained.intervention.is_none(),
                    "a second dequeue yields nothing — no double-processing"
                );
            });
    }
}

#[cfg(test)]
mod enqueue_refusal_reason_tests {
    use super::*;

    fn intervention(message_id: u64, text: &str, created_at: Instant) -> Intervention {
        Intervention {
            author_id: UserId::new(1),
            author_is_bot: false,
            message_id: MessageId::new(message_id),
            queued_generation: crate::services::discord::runtime_store::process_generation(),
            source_message_ids: vec![MessageId::new(message_id)],
            source_message_queued_generations: Vec::new(),
            source_text_segments: Vec::new(),
            text: text.to_string(),
            mode: InterventionMode::Soft,
            created_at,
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: false,
            pending_uploads: Vec::new(),
        }
    }

    fn intervention_with_sources(
        message_id: u64,
        source_ids: &[u64],
        text: &str,
        created_at: Instant,
    ) -> Intervention {
        Intervention {
            source_message_ids: source_ids.iter().copied().map(MessageId::new).collect(),
            source_message_queued_generations: Vec::new(),
            source_text_segments: Vec::new(),
            ..intervention(message_id, text, created_at)
        }
    }

    #[test]
    fn source_id_already_queued_is_tagged() {
        let now = Instant::now();
        let mut queue = vec![intervention(1, "hello", now)];
        let incoming = intervention(1, "hello again", now);
        let result = enqueue_intervention(&mut queue, incoming, None);
        assert!(!result.enqueued);
        assert_eq!(
            result.refusal_reason,
            Some(EnqueueRefusalReason::SourceIdAlreadyQueued),
        );
    }

    #[test]
    fn last_item_dedup_is_tagged() {
        let now = Instant::now();
        let mut queue = vec![intervention(1, "same text", now)];
        let incoming = intervention(2, "same text", now);
        let result = enqueue_intervention(&mut queue, incoming, None);
        assert!(!result.enqueued);
        assert_eq!(
            result.refusal_reason,
            Some(EnqueueRefusalReason::LastItemDedup),
        );
    }

    #[test]
    fn active_turn_source_id_is_tagged() {
        let now = Instant::now();
        let mut queue = Vec::new();
        let incoming = intervention(7, "already running", now);

        let result = enqueue_intervention(&mut queue, incoming, Some(MessageId::new(7)));

        assert!(!result.enqueued);
        assert_eq!(
            result.refusal_reason,
            Some(EnqueueRefusalReason::AlreadyActiveTurn),
        );
        assert!(queue.is_empty());
    }

    #[test]
    fn active_turn_partial_source_id_is_stripped_and_tail_enqueued() {
        let now = Instant::now();
        let mut queue = Vec::new();
        let active_id = MessageId::new(7);
        let tail_id = MessageId::new(8);
        let incoming =
            intervention_with_sources(tail_id.get(), &[active_id.get(), tail_id.get()], "M+N", now);

        let result = enqueue_intervention(&mut queue, incoming, Some(active_id));

        assert!(result.enqueued);
        assert_eq!(result.refusal_reason, None);
        assert_eq!(queue.len(), 1);
        assert_eq!(
            queue[0].source_message_ids,
            vec![tail_id],
            "partial active-source matches preserve the undelivered tail instead of refusing all"
        );
        assert_eq!(queue[0].message_id, tail_id);
    }

    #[tokio::test]
    async fn mailbox_enqueue_refuses_active_turn_source_id() {
        let registry = ChannelMailboxRegistry::default();
        let channel_id = ChannelId::new(4_107_001);
        let handle = registry.handle(channel_id);
        let active_msg_id = MessageId::new(4_107_101);

        assert!(
            handle
                .try_start_turn(Arc::new(CancelToken::new()), UserId::new(1), active_msg_id,)
                .await
        );

        let result = handle
            .enqueue(
                intervention(active_msg_id.get(), "already running", Instant::now()),
                QueuePersistenceContext::new(
                    &ProviderKind::Claude,
                    "already-active-turn-test",
                    None,
                ),
            )
            .await;

        assert!(!result.enqueued);
        assert_eq!(
            result.refusal_reason,
            Some(EnqueueRefusalReason::AlreadyActiveTurn),
        );
        assert!(handle.snapshot().await.intervention_queue.is_empty());
    }

    #[test]
    fn upload_bearing_interventions_are_not_deduped_by_empty_text() {
        let now = Instant::now();
        let mut first = intervention(1, "", now);
        first.pending_uploads = vec!["[File uploaded] one.png → /tmp/one.png (1 bytes)".into()];
        let mut second = intervention(2, "", now);
        second.pending_uploads = vec!["[File uploaded] two.png → /tmp/two.png (2 bytes)".into()];
        let mut queue = vec![first];

        let result = enqueue_intervention(&mut queue, second, None);

        assert!(result.enqueued);
        assert_eq!(result.refusal_reason, None);
        assert_eq!(queue.len(), 2);
    }

    #[test]
    fn refusal_reason_absent_on_success() {
        let now = Instant::now();
        let mut queue: Vec<Intervention> = Vec::new();
        let incoming = intervention(1, "first", now);
        let result = enqueue_intervention(&mut queue, incoming, None);
        assert!(result.enqueued);
        assert_eq!(result.refusal_reason, None);
    }
}

#[cfg(test)]
mod no_ttl_evict_tests {
    use super::front_requeue::requeue_intervention_front;
    use super::*;

    fn intervention_at(message_id: u64, created_at: Instant) -> Intervention {
        Intervention {
            author_id: UserId::new(1),
            author_is_bot: false,
            message_id: MessageId::new(message_id),
            queued_generation: crate::services::discord::runtime_store::process_generation(),
            source_message_ids: vec![MessageId::new(message_id)],
            source_message_queued_generations: Vec::new(),
            source_text_segments: Vec::new(),
            text: format!("msg-{message_id}"),
            mode: InterventionMode::Soft,
            created_at,
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: false,
            pending_uploads: Vec::new(),
        }
    }

    #[test]
    fn very_old_intervention_survives_prune() {
        let ancient = Instant::now();
        let now = ancient + Duration::from_secs(60 * 60);
        let mut queue = vec![intervention_at(1, ancient)];

        let exits = prune_interventions_at(&mut queue, now);

        assert_eq!(
            queue.len(),
            1,
            "an hour-old intervention must remain queued (no age eviction)"
        );
        assert_eq!(queue[0].message_id, MessageId::new(1));
        assert!(
            exits.is_empty(),
            "no QueueExitEvent should be produced for an old-but-under-cap queue"
        );
    }

    #[test]
    fn overflow_cap_still_evicts_oldest_as_overflow() {
        let now = Instant::now();
        let mut queue: Vec<Intervention> = (0..(MAX_INTERVENTIONS_PER_CHANNEL as u64 + 3))
            .map(|i| intervention_at(i + 1, now))
            .collect();

        let exits = prune_interventions_at(&mut queue, now);

        assert_eq!(
            queue.len(),
            MAX_INTERVENTIONS_PER_CHANNEL,
            "overflow cap must bound the queue"
        );
        assert_eq!(exits.len(), 3, "the 3 oldest must be evicted");
        assert!(
            exits.iter().all(|e| e.kind == QueueExitKind::Overflow),
            "capacity eviction must be Overflow (#4260 dual r1), never Superseded/Expired"
        );
        assert_eq!(exits[0].intervention.message_id, MessageId::new(1));
        assert_eq!(exits[2].intervention.message_id, MessageId::new(3));
    }

    #[test]
    fn soft_probe_surfaces_overflow_exit_events() {
        let now = Instant::now();
        let mut queue: Vec<Intervention> = (0..(MAX_INTERVENTIONS_PER_CHANNEL as u64 + 2))
            .map(|i| intervention_at(i + 1, now))
            .collect();

        let probe = has_soft_intervention(&mut queue);

        assert_eq!(
            queue.len(),
            MAX_INTERVENTIONS_PER_CHANNEL,
            "overflow cap must still bound the queue"
        );
        assert_eq!(
            probe.queue_exit_events.len(),
            2,
            "the 2 oldest evicted entries must surface as exit events, not vanish"
        );
        assert!(
            probe
                .queue_exit_events
                .iter()
                .all(|e| e.kind == QueueExitKind::Overflow),
            "capacity eviction must carry the Overflow provenance"
        );
        assert_eq!(
            probe.queue_exit_events[0].intervention.message_id,
            MessageId::new(1),
            "the oldest (lowest id) must be the first evicted"
        );
    }

    #[test]
    fn requeue_tail_drain_is_overflow_and_cancel_is_not() {
        let now = Instant::now();
        let mut queue: Vec<Intervention> = (0..(MAX_INTERVENTIONS_PER_CHANNEL as u64))
            .map(|i| intervention_at(i + 2, now))
            .collect();
        let result =
            requeue_intervention_front(&mut queue, intervention_at(1, now), None, None, None);
        assert_eq!(
            result.queue_exit_events.len(),
            1,
            "one tail entry must be evicted"
        );
        assert_eq!(
            result.queue_exit_events[0].kind,
            QueueExitKind::Overflow,
            "requeue tail drain is a capacity evict — Overflow"
        );

        let mut queue = vec![intervention_at(9, now)];
        let result = cancel_soft_intervention_by_primary_message_id(&mut queue, MessageId::new(9));
        assert!(result.removed.is_some());
        assert!(
            result
                .queue_exit_events
                .iter()
                .all(|e| e.kind == QueueExitKind::Cancelled),
            "user cancel must stay Cancelled"
        );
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

    fn marker_file_path(
        root: &Path,
        provider: &ProviderKind,
        token_hash: &str,
        channel_id: ChannelId,
    ) -> PathBuf {
        root.join("runtime")
            .join("discord_pending_queue")
            .join(provider.as_str())
            .join(token_hash)
            .join(format!("{}.dispatch", channel_id.get()))
    }

    fn read_saved_items(
        root: &Path,
        provider: &ProviderKind,
        token_hash: &str,
        channel_id: ChannelId,
    ) -> Vec<PendingQueueItem> {
        let path = queue_file_path(root, provider, token_hash, channel_id);
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn make_intervention(message_id: u64, text: &str) -> Intervention {
        Intervention {
            author_id: UserId::new(100),
            author_is_bot: false,
            message_id: MessageId::new(message_id),
            queued_generation: crate::services::discord::runtime_store::process_generation(),
            source_message_ids: vec![MessageId::new(message_id)],
            source_message_queued_generations: Vec::new(),
            source_text_segments: Vec::new(),
            text: text.to_string(),
            mode: InterventionMode::Soft,
            created_at: Instant::now(),
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: false,
            pending_uploads: Vec::new(),
        }
    }

    fn run_async<F: std::future::Future>(fut: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(fut)
    }

    #[test]
    fn take_next_soft_writes_pending_dispatch_marker_with_head() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "dispatch-marker-take";
            let channel_id = ChannelId::new(4_024_210);
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let head = make_intervention(4_024_211, "head");
            handle
                .replace_queue(vec![head.clone()], persistence.clone())
                .await;

            let taken = handle.take_next_soft(persistence).await;

            assert_eq!(
                taken.intervention.as_ref().map(|item| item.message_id),
                Some(head.message_id)
            );
            assert!(
                taken.dispatch_lease.is_some(),
                "dequeued dispatches must return a caller-held lease"
            );
            let marker_path = marker_file_path(tmp.path(), &provider, token_hash, channel_id);
            let marker: PendingQueueItem =
                serde_json::from_str(&std::fs::read_to_string(marker_path).unwrap()).unwrap();
            assert_eq!(marker.message_id, head.message_id.get());
            assert_eq!(marker.text, "head");
        });
    }

    #[test]
    fn requeue_front_restores_head_and_clears_pending_dispatch_marker() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "dispatch-marker-requeue";
            let channel_id = ChannelId::new(4_024_220);
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let head = make_intervention(4_024_221, "head");
            handle
                .replace_queue(vec![head.clone()], persistence.clone())
                .await;
            let mut taken = handle.take_next_soft(persistence.clone()).await;
            let dispatch_lease = taken
                .dispatch_lease
                .take()
                .expect("dequeued head should carry a dispatch lease");
            let intervention = taken.intervention.take().expect("head should be dequeued");
            let marker_path = marker_file_path(tmp.path(), &provider, token_hash, channel_id);
            assert!(marker_path.exists());

            let requeue = handle
                .restore_dequeued_head(intervention, persistence, dispatch_lease.clone())
                .await;

            assert!(requeue.persistence_error.is_none());
            assert!(
                !marker_path.exists(),
                "successful requeue-front consumes the pending dispatch marker"
            );
            let saved = read_saved_items(tmp.path(), &provider, token_hash, channel_id);
            assert_eq!(saved.len(), 1);
            assert_eq!(saved[0].message_id, head.message_id.get());
        });
    }

    #[test]
    fn try_start_consumes_only_matching_pending_dispatch_marker() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "dispatch-marker-claim-identity";
            let channel_id = ChannelId::new(4_024_222);
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let marker_a = make_intervention(4_024_223, "marker-a");
            save_channel_pending_dispatch_marker(
                &provider, token_hash, channel_id, &marker_a, None,
            )
            .unwrap();
            handle.replace_queue(Vec::new(), persistence.clone()).await;

            assert!(
                handle
                    .try_start_turn(
                        Arc::new(CancelToken::new()),
                        UserId::new(7),
                        MessageId::new(4_024_224),
                    )
                    .await,
                "foreign turn C should claim the idle slot"
            );
            assert!(
                marker_file_path(tmp.path(), &provider, token_hash, channel_id).exists(),
                "foreign claim must not consume marker A"
            );
            let _ = handle.finish_turn(persistence.clone()).await;
            assert!(
                marker_file_path(tmp.path(), &provider, token_hash, channel_id).exists(),
                "foreign finish must not consume marker A"
            );

            assert!(
                handle
                    .try_start_turn(
                        Arc::new(CancelToken::new()),
                        UserId::new(7),
                        marker_a.message_id,
                    )
                    .await,
                "matching turn A should claim after C finishes"
            );
            assert!(
                !marker_file_path(tmp.path(), &provider, token_hash, channel_id).exists(),
                "matching claim consumes marker A"
            );
        });
    }

    #[test]
    fn finish_turn_consumes_matching_pending_dispatch_marker_backstop() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "dispatch-marker-finish-backstop";
            let channel_id = ChannelId::new(4_024_225);
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let marker = make_intervention(4_024_226, "marker");
            handle.replace_queue(Vec::new(), persistence.clone()).await;
            let reserved = make_intervention(4_024_225, "reserved");
            handle
                .replace_queue(vec![reserved.clone()], persistence.clone())
                .await;
            let taken = handle.take_next_soft(persistence.clone()).await;
            assert!(taken.dispatch_lease.is_some());
            assert!(
                handle
                    .try_start_turn(
                        Arc::new(CancelToken::new()),
                        UserId::new(7),
                        reserved.message_id
                    )
                    .await,
                "matching reserved turn should claim the idle slot"
            );
            let _ = handle.finish_turn(persistence.clone()).await;

            handle
                .restore_active_turn(
                    Arc::new(CancelToken::new()),
                    UserId::new(7),
                    marker.message_id,
                )
                .await;
            save_channel_pending_dispatch_marker(&provider, token_hash, channel_id, &marker, None)
                .unwrap();

            let finish = handle.finish_turn(persistence).await;

            assert!(finish.removed_token.is_some());
            assert!(
                !marker_file_path(tmp.path(), &provider, token_hash, channel_id).exists(),
                "finish backstop consumes the marker for its own active turn"
            );
        });
    }

    #[test]
    fn boot_load_is_read_only_and_actor_restores_marker_into_empty_queue_front() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "dispatch-marker-boot-empty";
            let channel_id = ChannelId::new(4_024_230);
            let marker = make_intervention(4_024_231, "marker head");
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            save_channel_pending_dispatch_marker(&provider, token_hash, channel_id, &marker, None)
                .unwrap();

            let (loaded, _) = load_channel_pending_queue(&provider, token_hash, channel_id);
            assert!(
                loaded.is_empty(),
                "queue loader must not import marker rows"
            );
            assert!(
                marker_file_path(tmp.path(), &provider, token_hash, channel_id).exists(),
                "boot scan must leave marker deletion to the actor"
            );
            let markers = load_pending_dispatch_markers(&provider, token_hash);
            assert_eq!(markers.len(), 1);
            assert_eq!(markers[0].intervention.message_id, marker.message_id);

            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let result = handle
                .merge_restored_dispatch_marker(markers[0].intervention.clone(), persistence)
                .await;

            assert_eq!(result.absorbed, 1);
            assert!(
                !marker_file_path(tmp.path(), &provider, token_hash, channel_id).exists(),
                "actor merge deletes marker after queue persist succeeds"
            );
            let saved = read_saved_items(tmp.path(), &provider, token_hash, channel_id);
            assert_eq!(saved[0].message_id, marker.message_id.get());
        });
    }

    #[test]
    fn boot_marker_merge_skips_when_live_marker_was_consumed_after_scan() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "dispatch-marker-boot-consumed-window";
            let channel_id = ChannelId::new(4_024_232);
            let marker = make_intervention(4_024_233, "marker consumed");
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            save_channel_pending_dispatch_marker(&provider, token_hash, channel_id, &marker, None)
                .unwrap();
            let markers = load_pending_dispatch_markers(&provider, token_hash);
            std::fs::remove_file(marker_file_path(
                tmp.path(),
                &provider,
                token_hash,
                channel_id,
            ))
            .unwrap();

            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let result = handle
                .merge_restored_dispatch_marker(markers[0].intervention.clone(), persistence)
                .await;

            assert_eq!(result.absorbed, 0);
            assert!(handle.snapshot().await.intervention_queue.is_empty());
            assert!(
                !marker_file_path(tmp.path(), &provider, token_hash, channel_id).exists(),
                "absent live marker must remain absent and must not be imported"
            );
        });
    }

    #[test]
    fn boot_marker_merge_skips_when_live_marker_was_replaced_after_scan() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "dispatch-marker-boot-replaced-window";
            let channel_id = ChannelId::new(4_024_234);
            let stale_marker = make_intervention(4_024_235, "stale marker");
            let live_marker = make_intervention(4_024_236, "live replacement");
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            save_channel_pending_dispatch_marker(
                &provider,
                token_hash,
                channel_id,
                &stale_marker,
                None,
            )
            .unwrap();
            let markers = load_pending_dispatch_markers(&provider, token_hash);
            save_channel_pending_dispatch_marker(
                &provider,
                token_hash,
                channel_id,
                &live_marker,
                None,
            )
            .unwrap();

            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let result = handle
                .merge_restored_dispatch_marker(markers[0].intervention.clone(), persistence)
                .await;

            assert_eq!(result.absorbed, 0);
            assert!(handle.snapshot().await.intervention_queue.is_empty());
            let marker: PendingQueueItem = serde_json::from_str(
                &std::fs::read_to_string(marker_file_path(
                    tmp.path(),
                    &provider,
                    token_hash,
                    channel_id,
                ))
                .unwrap(),
            )
            .unwrap();
            assert_eq!(
                marker.message_id,
                live_marker.message_id.get(),
                "newer live marker must remain untouched when stale boot copy is skipped"
            );
        });
    }

    #[test]
    fn hydrate_drops_marker_that_matches_active_turn_without_importing() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "dispatch-marker-active-hydrate";
            let channel_id = ChannelId::new(4_024_242);
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let marker = make_intervention(4_024_243, "active marker");
            handle.replace_queue(Vec::new(), persistence.clone()).await;
            handle
                .restore_active_turn(
                    Arc::new(CancelToken::new()),
                    UserId::new(7),
                    marker.message_id,
                )
                .await;
            save_channel_pending_dispatch_marker(&provider, token_hash, channel_id, &marker, None)
                .unwrap();

            let hydrate = handle.hydrate_pending_queue_from_disk(persistence).await;

            assert_eq!(hydrate.absorbed, 0);
            assert!(handle.snapshot().await.intervention_queue.is_empty());
            assert!(
                !marker_file_path(tmp.path(), &provider, token_hash, channel_id).exists(),
                "hydrate must consume an active-turn duplicate marker instead of importing it"
            );
        });
    }

    #[test]
    fn boot_actor_drops_marker_when_identity_already_queued() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "dispatch-marker-boot-duplicate";
            let channel_id = ChannelId::new(4_024_240);
            let queued = make_intervention(4_024_241, "queued");
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            handle
                .replace_queue(vec![queued.clone()], persistence.clone())
                .await;
            save_channel_pending_dispatch_marker(&provider, token_hash, channel_id, &queued, None)
                .unwrap();
            let markers = load_pending_dispatch_markers(&provider, token_hash);

            let result = handle
                .merge_restored_dispatch_marker(markers[0].intervention.clone(), persistence)
                .await;

            assert_eq!(result.absorbed, 0);
            assert_eq!(handle.snapshot().await.intervention_queue.len(), 1);
            assert!(
                !marker_file_path(tmp.path(), &provider, token_hash, channel_id).exists(),
                "duplicate marker must be dropped instead of duplicating the queue"
            );
        });
    }

    #[test]
    fn boot_actor_drops_marker_that_matches_active_turn() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "dispatch-marker-boot-active";
            let channel_id = ChannelId::new(4_024_244);
            let marker = make_intervention(4_024_245, "active marker");
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            handle.replace_queue(Vec::new(), persistence.clone()).await;
            handle
                .restore_active_turn(
                    Arc::new(CancelToken::new()),
                    UserId::new(7),
                    marker.message_id,
                )
                .await;
            save_channel_pending_dispatch_marker(&provider, token_hash, channel_id, &marker, None)
                .unwrap();
            let markers = load_pending_dispatch_markers(&provider, token_hash);

            let result = handle
                .merge_restored_dispatch_marker(markers[0].intervention.clone(), persistence)
                .await;

            assert_eq!(result.absorbed, 0);
            assert!(handle.snapshot().await.intervention_queue.is_empty());
            assert!(
                !marker_file_path(tmp.path(), &provider, token_hash, channel_id).exists(),
                "boot marker recovery must consume active-turn duplicate markers"
            );
        });
    }

    #[test]
    fn boot_actor_drops_marker_that_matches_recovery_restored_inflight() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "dispatch-marker-boot-recovery-active";
            let channel_id = ChannelId::new(4_024_255);
            let marker = make_intervention(4_024_256, "recovery active marker");
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            handle.replace_queue(Vec::new(), persistence.clone()).await;
            let recovery = handle
                .recovery_kickoff(
                    Arc::new(CancelToken::new()),
                    UserId::new(7),
                    Some(marker.message_id),
                )
                .await;
            assert!(recovery.activated_turn());
            save_channel_pending_dispatch_marker(&provider, token_hash, channel_id, &marker, None)
                .unwrap();
            let markers = load_pending_dispatch_markers(&provider, token_hash);

            let result = handle
                .merge_restored_dispatch_marker(markers[0].intervention.clone(), persistence)
                .await;

            assert_eq!(result.absorbed, 0);
            assert!(handle.snapshot().await.intervention_queue.is_empty());
            assert!(
                !marker_file_path(tmp.path(), &provider, token_hash, channel_id).exists(),
                "boot marker merge after inflight restore must consume the active duplicate"
            );
        });
    }

    #[test]
    fn boot_marker_merge_bails_out_while_dispatch_reservation_is_live() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "dispatch-marker-boot-reserved";
            let channel_id = ChannelId::new(4_024_257);
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let head = make_intervention(4_024_258, "reserved head");
            handle
                .replace_queue(vec![head.clone()], persistence.clone())
                .await;
            let taken = handle.take_next_soft(persistence.clone()).await;
            assert_eq!(
                taken.intervention.as_ref().map(|item| item.message_id),
                Some(head.message_id)
            );
            let markers = load_pending_dispatch_markers(&provider, token_hash);

            let result = handle
                .merge_restored_dispatch_marker(markers[0].intervention.clone(), persistence)
                .await;

            assert_eq!(result.absorbed, 0);
            assert!(
                handle.snapshot().await.pending_user_dispatch == Some(head.message_id),
                "boot merge must not clear the live dequeue reservation"
            );
            assert!(
                marker_file_path(tmp.path(), &provider, token_hash, channel_id).exists(),
                "same-id boot marker must remain as the backstop while the reservation is live"
            );
        });
    }

    #[test]
    fn take_next_soft_restores_marker_only_head_before_dequeue() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "dispatch-marker-take-restore";
            let channel_id = ChannelId::new(4_024_246);
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let marker_a = make_intervention(4_024_247, "marker only");
            let queued_b = make_intervention(4_024_248, "queued b");
            handle
                .replace_queue(vec![queued_b.clone()], persistence.clone())
                .await;
            save_channel_pending_dispatch_marker(
                &provider, token_hash, channel_id, &marker_a, None,
            )
            .unwrap();

            let taken = handle.take_next_soft(persistence).await;

            assert_eq!(
                taken.intervention.as_ref().map(|item| item.message_id),
                Some(marker_a.message_id),
                "marker-only A is restored to the front before queued B is dequeued"
            );
            let saved = read_saved_items(tmp.path(), &provider, token_hash, channel_id);
            assert_eq!(saved.len(), 1);
            assert_eq!(saved[0].message_id, queued_b.message_id.get());
            let marker: PendingQueueItem = serde_json::from_str(
                &std::fs::read_to_string(marker_file_path(
                    tmp.path(),
                    &provider,
                    token_hash,
                    channel_id,
                ))
                .unwrap(),
            )
            .unwrap();
            assert_eq!(
                marker.message_id,
                marker_a.message_id.get(),
                "dequeued restored head gets a fresh pending-dispatch marker"
            );
        });
    }

    #[test]
    fn requeue_front_rejects_pending_source_and_preserves_reservation_4797() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "requeue-front-pending-4797";
            let channel_id = ChannelId::new(4_797_201);
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let head = make_intervention(4_797_202, "pending A");
            handle
                .replace_queue(vec![head.clone()], persistence.clone())
                .await;
            let taken = handle.take_next_soft(persistence.clone()).await;
            assert_eq!(
                taken.intervention.as_ref().map(|item| item.message_id),
                Some(head.message_id)
            );

            let result = handle.requeue_front(head.clone(), persistence).await;

            assert!(!result.enqueued);
            assert_eq!(
                result.refusal_reason,
                Some(EnqueueRefusalReason::SourceIdPendingOrActive)
            );
            let snapshot = handle.snapshot().await;
            assert!(snapshot.intervention_queue.is_empty());
            assert_eq!(snapshot.pending_user_dispatch, Some(head.message_id));
            assert!(
                marker_file_path(tmp.path(), &provider, token_hash, channel_id).exists(),
                "pending duplicate refusal must preserve the dispatch marker"
            );
        });
    }

    #[test]
    fn requeue_front_rejects_active_source_4797() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "requeue-front-active-4797";
            let channel_id = ChannelId::new(4_797_203);
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let head = make_intervention(4_797_204, "active A");
            assert!(
                handle
                    .try_start_turn(
                        Arc::new(CancelToken::new()),
                        head.author_id,
                        head.message_id
                    )
                    .await
            );

            let result = handle.requeue_front(head.clone(), persistence).await;

            assert!(!result.enqueued);
            assert_eq!(
                result.refusal_reason,
                Some(EnqueueRefusalReason::SourceIdPendingOrActive)
            );
            let snapshot = handle.snapshot().await;
            assert!(snapshot.intervention_queue.is_empty());
            assert_eq!(snapshot.active_user_message_id, Some(head.message_id));
        });
    }

    fn merged_intervention(primary: u64, source: u64) -> Intervention {
        let mut intervention = make_intervention(primary, "merged retry");
        intervention.source_message_ids = vec![MessageId::new(source), MessageId::new(primary)];
        intervention
    }

    #[test]
    fn requeue_front_rejects_merged_source_pending_4797() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());
        run_async(async {
            let provider = ProviderKind::Claude;
            let channel_id = ChannelId::new(4_797_205);
            let persistence = QueuePersistenceContext::new(&provider, "merged-pending", None);
            let handle = ChannelMailboxRegistry::default().handle(channel_id);
            let source = make_intervention(4_797_206, "source A");
            handle
                .replace_queue(vec![source.clone()], persistence.clone())
                .await;
            let _taken = handle.take_next_soft(persistence.clone()).await;

            let result = handle
                .requeue_front(
                    merged_intervention(4_797_207, source.message_id.get()),
                    persistence,
                )
                .await;

            assert!(!result.enqueued);
            assert_eq!(
                result.refusal_reason,
                Some(EnqueueRefusalReason::SourceIdPendingOrActive)
            );
            assert_eq!(
                handle.snapshot().await.pending_user_dispatch,
                Some(source.message_id)
            );
        });
    }

    #[test]
    fn requeue_front_rejects_merged_source_active_4797() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());
        run_async(async {
            let provider = ProviderKind::Claude;
            let channel_id = ChannelId::new(4_797_208);
            let persistence = QueuePersistenceContext::new(&provider, "merged-active", None);
            let handle = ChannelMailboxRegistry::default().handle(channel_id);
            let source_id = MessageId::new(4_797_209);
            assert!(
                handle
                    .try_start_turn(Arc::new(CancelToken::new()), UserId::new(1), source_id)
                    .await
            );

            let result = handle
                .requeue_front(merged_intervention(4_797_210, source_id.get()), persistence)
                .await;

            assert!(!result.enqueued);
            assert_eq!(
                result.refusal_reason,
                Some(EnqueueRefusalReason::SourceIdPendingOrActive)
            );
        });
    }

    #[test]
    fn requeue_front_rejects_merged_source_queued_4797() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());
        run_async(async {
            let provider = ProviderKind::Claude;
            let channel_id = ChannelId::new(4_797_211);
            let persistence = QueuePersistenceContext::new(&provider, "merged-queued", None);
            let handle = ChannelMailboxRegistry::default().handle(channel_id);
            let source = make_intervention(4_797_212, "queued A");
            handle
                .replace_queue(vec![source.clone()], persistence.clone())
                .await;

            let result = handle
                .requeue_front(
                    merged_intervention(4_797_213, source.message_id.get()),
                    persistence,
                )
                .await;

            assert!(!result.enqueued);
            assert_eq!(
                result.refusal_reason,
                Some(EnqueueRefusalReason::SourceIdAlreadyQueued)
            );
            assert_eq!(handle.snapshot().await.intervention_queue.len(), 1);
        });
    }

    #[test]
    fn take_next_soft_returns_busy_while_dispatch_reservation_is_live() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "dispatch-marker-single-slot";
            let channel_id = ChannelId::new(4_024_249);
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let head = make_intervention(4_024_250, "head");
            handle
                .replace_queue(vec![head.clone()], persistence.clone())
                .await;

            let first = handle.take_next_soft(persistence.clone()).await;
            let second = handle.take_next_soft(persistence).await;

            assert_eq!(
                first.intervention.as_ref().map(|item| item.message_id),
                Some(head.message_id)
            );
            assert!(second.intervention.is_none());
            assert!(
                marker_file_path(tmp.path(), &provider, token_hash, channel_id).exists(),
                "busy reservation keeps the marker as the durable backstop"
            );
        });
    }

    #[test]
    fn live_dispatch_lease_blocks_orphan_self_heal_even_after_threshold() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "dispatch-marker-live-lease";
            let channel_id = ChannelId::new(4_024_266);
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let head = make_intervention(4_024_267, "slow live dispatch");
            handle
                .replace_queue(vec![head.clone()], persistence.clone())
                .await;
            let taken = handle.take_next_soft(persistence.clone()).await;
            assert!(taken.dispatch_lease.is_some());
            handle
                .age_inbound_waits_for_test(
                    PENDING_USER_DISPATCH_LEASE_ORPHAN_AFTER + Duration::from_secs(60),
                )
                .await;

            let second = handle.take_next_soft(persistence).await;

            assert!(second.intervention.is_none());
            assert_eq!(
                handle.snapshot().await.pending_user_dispatch,
                Some(head.message_id)
            );
            assert!(
                marker_file_path(tmp.path(), &provider, token_hash, channel_id).exists(),
                "live slow dispatch keeps its marker backstop without being stolen"
            );
        });
    }

    #[test]
    fn abandon_pending_dispatch_consumes_marker_and_next_head_dispatches() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "dispatch-marker-abandon";
            let channel_id = ChannelId::new(4_024_259);
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let dropped = make_intervention(4_024_260, "stale dispatch");
            let next = make_intervention(4_024_261, "next dispatch");
            handle
                .replace_queue(vec![dropped.clone(), next.clone()], persistence.clone())
                .await;

            let first = handle.take_next_soft(persistence.clone()).await;
            assert!(first.dispatch_lease.is_some());
            assert_eq!(
                first.intervention.as_ref().map(|item| item.message_id),
                Some(dropped.message_id)
            );
            handle
                .abandon_pending_dispatch(dropped.message_id, persistence.clone())
                .await;
            let second = handle.take_next_soft(persistence).await;

            assert_eq!(
                second.intervention.as_ref().map(|item| item.message_id),
                Some(next.message_id),
                "abandoning the dropped head must let the next queued head dispatch"
            );
            assert!(
                marker_file_path(tmp.path(), &provider, token_hash, channel_id).exists(),
                "the next dispatched head receives its own durable marker"
            );
        });
    }

    #[test]
    fn stale_dispatch_reservation_self_heals_from_marker_on_next_take() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "dispatch-marker-stale-reservation";
            let channel_id = ChannelId::new(4_024_262);
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let head = make_intervention(4_024_263, "task died before claim");
            handle
                .replace_queue(vec![head.clone()], persistence.clone())
                .await;
            let first = handle.take_next_soft(persistence.clone()).await;
            assert_eq!(
                first.intervention.as_ref().map(|item| item.message_id),
                Some(head.message_id)
            );
            drop(first);
            handle
                .age_inbound_waits_for_test(
                    PENDING_USER_DISPATCH_LEASE_ORPHAN_AFTER + Duration::from_secs(1),
                )
                .await;

            let healed = handle.take_next_soft(persistence).await;

            assert_eq!(
                healed.intervention.as_ref().map(|item| item.message_id),
                Some(head.message_id),
                "stale reservation should restore the marker head and dequeue it again"
            );
            assert!(
                marker_file_path(tmp.path(), &provider, token_hash, channel_id).exists(),
                "the re-dispatched head gets a fresh marker backstop"
            );
        });
    }

    #[test]
    fn valve_cleared_marker_is_not_imported_until_grace_expires() {
        import_valve_cleared_marker_aged_past_its_windows_by(Duration::from_secs(1));
    }

    #[test]
    fn valve_cleared_marker_grace_expires_at_an_age_no_host_uptime_reaches() {
        assert!(Instant::now().checked_sub(Duration::MAX).is_none());
        import_valve_cleared_marker_aged_past_its_windows_by(Duration::MAX);
    }

    fn import_valve_cleared_marker_aged_past_its_windows_by(past: Duration) {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "dispatch-marker-valve-grace";
            let channel_id = ChannelId::new(4_024_264);
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let head = make_intervention(4_024_265, "valve-cleared head");
            handle
                .replace_queue(vec![head.clone()], persistence.clone())
                .await;
            let taken = handle.take_next_soft(persistence.clone()).await;
            assert_eq!(
                taken.intervention.as_ref().map(|item| item.message_id),
                Some(head.message_id)
            );
            let token = Arc::new(CancelToken::new());
            let claim = MessageId::new(9_000);
            let yielding = handle
                .try_start_turn_kinded_with_persistence(
                    token.clone(),
                    UserId::new(1),
                    claim,
                    ActiveTurnKind::UserOrAgent,
                    TurnAdmissionOrder::BehindQueue,
                    persistence.clone(),
                )
                .await;
            assert!(!yielding.started);
            handle
                .age_inbound_waits_for_test(
                    inbound_order::INBOUND_ORDER_FAIL_OPEN_AFTER.saturating_add(past),
                )
                .await;
            let fail_open = handle
                .try_start_turn_kinded_with_persistence(
                    token,
                    UserId::new(1),
                    claim,
                    ActiveTurnKind::UserOrAgent,
                    TurnAdmissionOrder::BehindQueue,
                    persistence.clone(),
                )
                .await;
            assert!(fail_open.started);
            drop(taken);
            assert_eq!(handle.snapshot().await.pending_user_dispatch, None);

            let within_grace = handle
                .hydrate_pending_queue_from_disk(persistence.clone())
                .await;
            assert_eq!(within_grace.absorbed, 0);
            assert!(handle.snapshot().await.intervention_queue.is_empty());
            assert!(
                marker_file_path(tmp.path(), &provider, token_hash, channel_id).exists(),
                "within grace the marker stays durable but is not imported"
            );

            handle
                .age_valve_cleared_dispatch_for_test(
                    VALVE_CLEARED_DISPATCH_MARKER_GRACE.saturating_add(past),
                )
                .await;
            let after_grace = handle.hydrate_pending_queue_from_disk(persistence).await;

            assert_eq!(after_grace.absorbed, 1);
            assert_eq!(handle.snapshot().await.intervention_queue.len(), 1);
            assert!(
                !marker_file_path(tmp.path(), &provider, token_hash, channel_id).exists(),
                "after grace the marker imports exactly once and is consumed"
            );
        });
    }

    #[test]
    fn take_next_soft_unreadable_queue_keeps_queue_and_writes_no_marker() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "dispatch-marker-persist-fail";
            let channel_id = ChannelId::new(4_024_250);
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let head = make_intervention(4_024_251, "head");
            handle
                .replace_queue(vec![head.clone()], persistence.clone())
                .await;

            let queue_path = queue_file_path(tmp.path(), &provider, token_hash, channel_id);
            std::fs::remove_file(&queue_path).unwrap();
            std::fs::create_dir(&queue_path).unwrap();

            let taken = handle.take_next_soft(persistence).await;

            assert!(taken.intervention.is_none());
            assert!(taken.dispatch_lease.is_none());
            assert!(taken.persistence_error.is_some());
            assert_eq!(handle.snapshot().await.intervention_queue.len(), 1);
            assert_eq!(
                handle.snapshot().await.intervention_queue[0].message_id,
                head.message_id
            );
            assert!(
                !marker_file_path(tmp.path(), &provider, token_hash, channel_id).exists(),
                "an unreadable queue file stops the take before any head is dequeued"
            );
        });
    }

    #[test]
    fn take_next_soft_final_persist_failure_restores_head_and_keeps_marker() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "dispatch-marker-final-persist-fail";
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            let registry = ChannelMailboxRegistry::default();
            for (channel, ids) in [
                (4_024_254, vec![4_024_255, 4_024_256]),
                (4_024_257, vec![4_024_258]),
            ] {
                let channel_id = ChannelId::new(channel);
                let handle = registry.handle(channel_id);
                let queue: Vec<Intervention> = ids
                    .iter()
                    .map(|id| make_intervention(*id, "queued"))
                    .collect();
                handle.replace_queue(queue, persistence.clone()).await;
                let ids_of = |queue: &[Intervention]| -> Vec<u64> {
                    queue.iter().map(|item| item.message_id.get()).collect()
                };
                let disk_ids =
                    || ids_of(&load_channel_pending_queue(&provider, token_hash, channel_id).0);
                let marker_id = || {
                    load_channel_pending_dispatch_marker(&provider, token_hash, channel_id)
                        .map(|(marker, _)| marker.message_id.get())
                };

                pending_queue_persistence::save_fault::fail_next(channel_id);
                let taken = handle.take_next_soft(persistence.clone()).await;

                assert!(taken.intervention.is_none(), "{channel}");
                assert!(taken.dispatch_lease.is_none(), "{channel}");
                assert!(taken.queue_exit_events.is_empty(), "{channel}");
                assert!(taken.persistence_error.is_some(), "{channel}");
                let snapshot = handle.snapshot().await;
                assert_eq!(
                    ids_of(&snapshot.intervention_queue),
                    ids,
                    "{channel} memory"
                );
                assert_eq!(snapshot.pending_user_dispatch, None, "{channel}");
                assert_eq!(disk_ids(), ids, "{channel} disk");
                assert_eq!(marker_id(), Some(ids[0]), "{channel} marker");

                let retried = handle.take_next_soft(persistence.clone()).await;
                assert_eq!(
                    retried.intervention.map(|item| item.message_id.get()),
                    Some(ids[0])
                );
                assert!(retried.dispatch_lease.is_some() && retried.persistence_error.is_none());
                assert_eq!(disk_ids(), ids[1..], "{channel} disk after retry");
                assert_eq!(marker_id(), Some(ids[0]), "{channel} marker after retry");
            }
        });
    }

    #[test]
    fn purge_queue_clears_live_dispatch_reservation_and_marker() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        run_async(async {
            let provider = ProviderKind::Claude;
            let token_hash = "dispatch-marker-purge";
            let channel_id = ChannelId::new(4_024_252);
            let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel_id);
            let head = make_intervention(4_024_253, "purged draft");
            handle
                .replace_queue(vec![head.clone()], persistence.clone())
                .await;
            let taken = handle.take_next_soft(persistence.clone()).await;
            assert_eq!(
                taken.intervention.as_ref().map(|item| item.message_id),
                Some(head.message_id)
            );
            assert!(marker_file_path(tmp.path(), &provider, token_hash, channel_id).exists());

            let purge = handle.purge_queue(persistence.clone(), false).await;
            let hydrate = handle.hydrate_pending_queue_from_disk(persistence).await;
            let boot_queues = load_pending_queues(&provider, token_hash);
            let boot_markers = load_pending_dispatch_markers(&provider, token_hash);

            assert_eq!(
                purge.drained, 0,
                "dequeued reservation already left no queued item"
            );
            assert!(
                !marker_file_path(tmp.path(), &provider, token_hash, channel_id).exists(),
                "purge must delete the live pending-dispatch marker"
            );
            assert_eq!(hydrate.absorbed, 0);
            assert!(handle.snapshot().await.intervention_queue.is_empty());
            assert!(!boot_queues.contains_key(&channel_id));
            assert!(boot_markers.is_empty());
        });
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn enqueue_rolls_back_when_pending_queue_persistence_fails() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());
        std::fs::write(tmp.path().join("runtime"), "not-a-directory").unwrap();

        let provider = ProviderKind::Codex;
        let token_hash = "unwritable-pending-queue";
        let channel_id = ChannelId::new(2_867_001);
        let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
        let direct_error = save_channel_queue(
            &provider,
            token_hash,
            channel_id,
            &[make_intervention(2_867_002, "must persist")],
            None,
        )
        .expect_err("direct pending queue write must surface persistence failure");
        assert!(
            direct_error.contains("create_dir_all") || direct_error.contains("Not a directory")
        );

        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(channel_id);
        let result = handle
            .enqueue(
                make_intervention(2_867_003, "must not be accepted without disk"),
                persistence,
            )
            .await;

        assert!(!result.enqueued);
        assert_eq!(result.refusal_reason, None);
        assert!(result.persistence_error.is_some());
        let snapshot = handle.snapshot().await;
        assert!(
            snapshot.intervention_queue.is_empty(),
            "mailbox must roll back non-durable queued work"
        );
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

        save_channel_queue(&provider, token_hash, channel_id, &[intervention], None).unwrap();

        let path = tmp
            .path()
            .join("runtime")
            .join("discord_pending_queue")
            .join(provider.as_str())
            .join(token_hash)
            .join(format!("{}.json", channel_id.get()));
        let saved: Vec<PendingQueueItem> =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert!(saved[0].author_is_bot);

        let loaded = load_pending_queues(&provider, token_hash);
        assert!(loaded[&channel_id][0].author_is_bot);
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

        save_channel_queue(
            &provider,
            token_hash,
            channel_id,
            std::slice::from_ref(&intervention),
            None,
        )
        .unwrap();

        let saved = read_saved_items(tmp.path(), &provider, token_hash, channel_id);
        assert_eq!(saved[0].pending_uploads, intervention.pending_uploads);

        let loaded = load_pending_queues(&provider, token_hash);
        assert_eq!(
            loaded[&channel_id][0].pending_uploads, intervention.pending_uploads,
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

        save_channel_queue(
            &provider,
            token_hash,
            channel_id,
            std::slice::from_ref(&intervention),
            None,
        )
        .unwrap();

        let saved = read_saved_items(tmp.path(), &provider, token_hash, channel_id);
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

        let loaded = load_pending_queues(&provider, token_hash);
        let loaded_sources = loaded[&channel_id][0].source_message_queued_generations();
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
    fn pending_queue_legacy_single_generation_sources_restore_with_defaulted_owner_list() {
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

        let loaded = load_pending_queues(&provider, token_hash);
        let loaded_sources = loaded[&channel_id][0].source_message_queued_generations();
        assert_eq!(
            loaded_sources
                .iter()
                .map(|source| (source.message_id, source.queued_generation))
                .collect::<Vec<_>>(),
            vec![(source_a, 81), (source_b, 81)]
        );
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn restart_drain_all_reports_pending_queue_persistence_errors() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        let provider = ProviderKind::Claude;
        let token_hash = "mailbox-restart-drain-failure";
        let channel_id = ChannelId::new(143);
        let registry = ChannelMailboxRegistry::default();

        registry
            .handle(channel_id)
            .replace_queue(
                vec![make_intervention(1, "queued item")],
                QueuePersistenceContext::new(&provider, token_hash, None),
            )
            .await;

        std::fs::remove_dir_all(tmp.path().join("runtime")).unwrap();
        std::fs::write(tmp.path().join("runtime"), "not-a-directory").unwrap();

        let drain = registry.restart_drain_all(&provider, token_hash).await;

        assert_eq!(drain.queued_count, 0);
        assert_eq!(drain.persistence_errors.len(), 1);
        assert_eq!(drain.persistence_errors[0].channel_id, channel_id);
        assert!(
            drain.persistence_errors[0].error.contains("create_dir_all")
                || drain.persistence_errors[0]
                    .error
                    .contains("Not a directory")
        );
    }
}

#[cfg(test)]
mod purge_queue_tests {
    use std::sync::Arc;
    use std::time::Instant;

    use poise::serenity_prelude::{ChannelId, MessageId, UserId};

    use crate::services::provider::ProviderKind;
    use crate::services::turn_orchestrator::test_support::lock_test_env;
    use crate::services::turn_orchestrator::{
        CancelToken, ChannelMailboxRegistry, Intervention, InterventionMode,
        QueuePersistenceContext,
    };

    fn make_intervention(message_id: u64, text: &str, created_at: Instant) -> Intervention {
        Intervention {
            author_id: UserId::new(1),
            author_is_bot: false,
            message_id: MessageId::new(message_id),
            queued_generation: crate::services::discord::runtime_store::process_generation(),
            source_message_ids: vec![MessageId::new(message_id)],
            source_message_queued_generations: Vec::new(),
            source_text_segments: Vec::new(),
            text: text.to_string(),
            mode: InterventionMode::Soft,
            created_at,
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: false,
            pending_uploads: Vec::new(),
        }
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn purge_queue_drains_queue_without_disturbing_active_turn() {
        let _env_lock = lock_test_env();
        let provider = ProviderKind::Claude;
        let registry = ChannelMailboxRegistry::default();
        let channel_id = ChannelId::new(2706);
        let handle = registry.handle(channel_id);
        let persistence = QueuePersistenceContext::new(&provider, "mailbox-purge-2706", None);
        let now = Instant::now();

        handle
            .replace_queue(
                vec![
                    make_intervention(20, "first", now),
                    make_intervention(21, "second", now),
                    make_intervention(22, "third", now),
                ],
                persistence.clone(),
            )
            .await;

        let active_token = Arc::new(CancelToken::new());
        handle
            .restore_active_turn(active_token.clone(), UserId::new(7), MessageId::new(70))
            .await;

        let purge = handle.purge_queue(persistence, false).await;
        assert_eq!(purge.drained, 3);
        assert!(!purge.cleared_active_anchor);

        let snapshot = handle.snapshot().await;
        assert!(snapshot.intervention_queue.is_empty());

        let surviving = handle.cancel_token().await.unwrap();
        assert!(surviving.is_some());
        assert!(Arc::ptr_eq(&surviving.unwrap(), &active_token));
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn purge_queue_is_idempotent_on_empty_mailbox() {
        let _env_lock = lock_test_env();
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
        assert!(handle.snapshot().await.intervention_queue.is_empty());
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn force_purge_clears_cancelled_active_anchor() {
        let _env_lock = lock_test_env();
        let provider = ProviderKind::Claude;
        let registry = ChannelMailboxRegistry::default();
        let channel_id = ChannelId::new(30290);
        let handle = registry.handle(channel_id);
        let persistence = QueuePersistenceContext::new(&provider, "mailbox-force-purge-3029", None);

        let active_token = Arc::new(CancelToken::new());
        handle
            .restore_active_turn(active_token.clone(), UserId::new(7), MessageId::new(70))
            .await;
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

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn force_purge_preserves_uncancelled_active_anchor() {
        let _env_lock = lock_test_env();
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
    use std::time::Instant;

    use poise::serenity_prelude::{ChannelId, MessageId, UserId};

    use crate::services::provider::ProviderKind;
    use crate::services::turn_orchestrator::test_support::TEST_ENV_LOCK;
    use crate::services::turn_orchestrator::{
        CancelToken, ChannelMailboxRegistry, Intervention, InterventionMode,
        QueuePersistenceContext, save_channel_queue,
    };

    fn make_intervention(message_id: u64, text: &str) -> Intervention {
        Intervention {
            author_id: UserId::new(1),
            author_is_bot: false,
            message_id: MessageId::new(message_id),
            queued_generation: crate::services::discord::runtime_store::process_generation(),
            source_message_ids: vec![MessageId::new(message_id)],
            source_message_queued_generations: Vec::new(),
            source_text_segments: Vec::new(),
            text: text.to_string(),
            mode: InterventionMode::Soft,
            created_at: Instant::now(),
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: false,
            pending_uploads: Vec::new(),
        }
    }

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
        let persistence = QueuePersistenceContext::new(&provider, token_hash, None);

        handle.replace_queue(Vec::new(), persistence).await;
        save_channel_queue(
            &provider,
            token_hash,
            channel_id,
            &[make_intervention(30, "disk-only queued prompt")],
            None,
        )
        .expect("seed disk-only pending queue");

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
        assert!(
            snapshot.intervention_queue.is_empty(),
            "finish_cancelled_turn must not hydrate disk-only pending queues",
        );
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

    #[tokio::test]
    async fn recovery_done_latch_short_circuits_late_subscribers() {
        let signal = RecoveryDoneSignal::new();
        signal.mark_done();
        tokio::time::timeout(std::time::Duration::from_millis(100), signal.wait())
            .await
            .expect("late subscriber should observe latched done state");
    }

    #[tokio::test]
    async fn recovery_done_reset_unlatches_for_next_cycle() {
        let signal = std::sync::Arc::new(RecoveryDoneSignal::new());
        signal.mark_done();
        signal.reset();
        let result =
            tokio::time::timeout(std::time::Duration::from_millis(50), signal.wait()).await;
        assert!(
            result.is_err(),
            "reset() should clear the latch so subsequent waits block until next mark_done"
        );
        let signal_for_task = signal.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            signal_for_task.mark_done();
        });
        tokio::time::timeout(std::time::Duration::from_millis(500), signal.wait())
            .await
            .expect("wait after reset should resolve when mark_done fires again");
    }

    #[tokio::test]
    async fn registry_recovery_done_is_globally_resolvable() {
        let registry = ChannelMailboxRegistry::default();
        let channel_id = ChannelId::new(99_443);
        let signal = registry.recovery_done(channel_id);
        let resolved = ChannelMailboxRegistry::global_handle(channel_id).expect("global handle");
        signal.mark_done();
        tokio::time::timeout(
            std::time::Duration::from_millis(50),
            resolved.recovery_done().wait(),
        )
        .await
        .expect("the global handle should carry the same recovery signal");
    }
}
