use std::{
    collections::HashMap,
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time,
};

use dashmap::DashMap;
use poise::serenity_prelude as serenity;
use serde::{Deserialize, Serialize};
use serenity::{ChannelId, MessageId};

use super::{SharedData, queue_reactions, reaction_lifecycle, runtime_store, settings};

// #4278: descendant module owns orphan-`⏳` defense while retaining access to
// the reconciler's private target store and persistence helpers.
mod orphan_sweep;
// #4554: mailbox-truth repair is isolated to keep this giant module net-zero.
#[cfg(unix)]
mod accept_pending;
mod api;
mod apply;
mod injected;
pub use api::*;
mod queue_repair;
#[cfg(any(test, feature = "test-support"))]
mod reaction_hook_test_support;
mod reaction_set;
mod resolution;
mod store;
// The TUI-direct prompt anchor `⏳ → ✅` completers the relay and the watcher call.
pub use orphan_sweep::sweep_orphan_tui_anchor_reactions;

const CONSUMED: &str = "native_consumed";
const TURN_VIEW_REACTIONS: [char; 7] = ['📬', '📥', '🔄', '⏳', '✅', '⚠', '🛑'];
const QUEUE_EXIT_FEEDBACK_REACTIONS: [char; 3] = ['🚫', '⌛', '⏏'];
/// Marks on a message a busy turn's pane took or may have taken; never tracked as turn view state.
const INJECTION_REACTIONS: [char; 3] = ['⏳', '➕', '❓'];
const PERSISTED_STATE_VERSION: u32 = 1;
const LEGACY_QUEUED_HOURGLASS_STATE_VERSION: u32 = 2;
const QUEUED_MARKER_ONLY_STATE_VERSION: u32 = 3;
const LIVE_QUEUED_MARKER_STATE_VERSION: u32 = 4;
const RECENTLY_FINALIZED_TARGET_MAX: usize = 1024;
const RECENTLY_FINALIZED_TARGET_TTL: time::Duration = time::Duration::from_secs(10 * 60);

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum TurnViewState {
        Queued => "queued",
        QueuedMerged => "queued_merged",
        QueuedReconcile => "queued_reconcile",
        Pending => "pending",
        Joined => "joined",
        Completed => "completed",
        Failed => "failed",
        Stopped => "stopped",
        None => "none",
    }
    fn as_str(self) -> &'static str
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnViewDelivery {
    Delivered,
    Failed,
    FailedPermanent,
}

impl TurnViewDelivery {
    fn delivered(self) -> bool {
        matches!(self, Self::Delivered)
    }

    fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::FailedPermanent, _) | (_, Self::FailedPermanent) => Self::FailedPermanent,
            (Self::Failed, _) | (_, Self::Failed) => Self::Failed,
            _ => Self::Delivered,
        }
    }

    fn from_reaction_error_status(status: Option<u16>) -> Self {
        if status.is_some_and(super::placeholder_sweeper::is_permanent_message_gone_status) {
            Self::FailedPermanent
        } else {
            Self::Failed
        }
    }
}

impl TurnViewState {
    fn from_str(value: &str) -> Option<Self> {
        match value {
            "queued" => Some(Self::Queued),
            "queued_merged" => Some(Self::QueuedMerged),
            "queued_reconcile" => Some(Self::QueuedReconcile),
            "pending" => Some(Self::Pending),
            "joined" => Some(Self::Joined),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "stopped" => Some(Self::Stopped),
            "none" => Some(Self::None),
            _ => None,
        }
    }

    fn terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Stopped)
    }

    fn is_queue_marker(self) -> bool {
        matches!(
            self,
            Self::Queued | Self::QueuedMerged | Self::QueuedReconcile
        )
    }

    fn from_queue_marker_emoji(emoji: char) -> Option<Self> {
        match emoji {
            queue_reactions::QUEUE_STANDALONE_PENDING_REACTION => Some(Self::Queued),
            queue_reactions::QUEUE_RECONCILE_PENDING_REACTION => Some(Self::QueuedReconcile),
            _ => None,
        }
    }

    fn started_or_terminal(self) -> bool {
        matches!(
            self,
            Self::Pending | Self::Completed | Self::Failed | Self::Stopped
        )
    }
}

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub(in crate::services::discord) enum TurnViewTargetKind {
        IntakeUserMessage => "intake_user_message",
        TuiDirectBotAnchor => "tui_direct_bot_anchor",
    }
    fn as_str(self) -> &'static str
);

impl TurnViewTargetKind {
    fn from_str(value: &str) -> Option<Self> {
        match value {
            "intake_user_message" => Some(Self::IntakeUserMessage),
            "tui_direct_bot_anchor" => Some(Self::TuiDirectBotAnchor),
            _ => None,
        }
    }

    fn identity_label(self) -> &'static str {
        match self {
            Self::IntakeUserMessage => "intake",
            Self::TuiDirectBotAnchor => "provider",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TurnViewTarget {
    pub(in crate::services::discord) kind: TurnViewTargetKind,
    pub channel_id: ChannelId,
    pub message_id: MessageId,
}

impl TurnViewTarget {
    pub fn intake_user_message(channel_id: ChannelId, message_id: MessageId) -> Self {
        Self {
            kind: TurnViewTargetKind::IntakeUserMessage,
            channel_id,
            message_id,
        }
    }

    pub(in crate::services::discord) fn tui_direct_bot_anchor(
        channel_id: ChannelId,
        message_id: MessageId,
    ) -> Self {
        Self {
            kind: TurnViewTargetKind::TuiDirectBotAnchor,
            channel_id,
            message_id,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnViewOwner {
    generation: u64,
    turn_id: String,
}

impl TurnViewOwner {
    pub(in crate::services::discord) fn new(generation: u64, turn_id: impl Into<String>) -> Self {
        Self {
            generation,
            turn_id: turn_id.into(),
        }
    }

    pub fn for_message(channel_id: ChannelId, message_id: MessageId, generation: u64) -> Self {
        Self::new(
            generation,
            format!("discord:{}:{}", channel_id.get(), message_id.get()),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TurnStartAttempt(u64);

impl TurnStartAttempt {
    fn get(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TurnViewStartRecord {
    delivered: bool,
    attempt: Option<TurnStartAttempt>,
}

impl TurnViewStartRecord {
    pub(in crate::services::discord) fn delivered(self) -> bool {
        self.delivered
    }

    pub fn attempt(self) -> Option<TurnStartAttempt> {
        self.attempt
    }
}

#[derive(Clone)]
pub enum TurnViewIdentity {
    IntakeHttp(Arc<serenity::http::Http>),
    IntakeShared,
    ProviderBot,
    #[cfg(any(test, feature = "test-support"))]
    Test(&'static str),
}

#[derive(Clone)]
struct ResolvedIdentity {
    label: String,
    token_hash: Option<String>,
    http: Arc<serenity::http::Http>,
}

#[derive(Clone)]
struct AppliedTarget {
    owner: TurnViewOwner,
    applied: TurnViewState,
    identity: ResolvedIdentity,
    start_attempt: Option<TurnStartAttempt>,
    early_accept: bool,
    classifier_abort_attempt: Option<TurnStartAttempt>,
    legacy_queue_reactions: Vec<char>,
}

#[derive(Clone, Copy)]
struct RecentlyFinalizedTarget {
    generation: u64,
    state: TurnViewState,
    recorded_at: time::Instant,
}

#[derive(Default)]
struct RecentlyFinalizedTargets {
    targets: HashMap<TurnViewTarget, RecentlyFinalizedTarget>,
}

impl RecentlyFinalizedTargets {
    fn state(&self, target: TurnViewTarget, generation: u64) -> Option<TurnViewState> {
        self.targets
            .get(&target)
            .filter(|entry| {
                generation <= entry.generation
                    && entry.recorded_at.elapsed() <= RECENTLY_FINALIZED_TARGET_TTL
            })
            .map(|entry| entry.state)
    }

    fn remember(&mut self, target: TurnViewTarget, generation: u64, state: TurnViewState) {
        let now = time::Instant::now();
        self.prune(now);
        self.targets
            .entry(target)
            .and_modify(|entry| {
                if generation >= entry.generation {
                    entry.generation = generation;
                    entry.state = state;
                    entry.recorded_at = now;
                }
            })
            .or_insert(RecentlyFinalizedTarget {
                generation,
                state,
                recorded_at: now,
            });
        while self.targets.len() > RECENTLY_FINALIZED_TARGET_MAX {
            let Some(oldest) = self
                .targets
                .iter()
                .min_by_key(|(_, entry)| entry.recorded_at)
                .map(|(target, _)| *target)
            else {
                break;
            };
            self.targets.remove(&oldest);
        }
    }

    fn prune(&mut self, now: time::Instant) {
        self.targets.retain(|_, entry| {
            now.duration_since(entry.recorded_at) <= RECENTLY_FINALIZED_TARGET_TTL
        });
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedTargetState {
    version: u32,
    provider: String,
    kind: String,
    channel_id: u64,
    message_id: u64,
    owner_generation: u64,
    owner_turn_id: String,
    applied: String,
    identity_label: String,
    #[serde(default)]
    token_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    start_attempt_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    accept_attempt_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    classifier_abort_attempt_id: Option<u64>,
}

#[derive(Default)]
pub struct TurnViewReconciler {
    injected: injected::Pending,
    targets: DashMap<TurnViewTarget, AppliedTarget>,
    target_locks: std::sync::Mutex<HashMap<TurnViewTarget, Arc<tokio::sync::Mutex<()>>>>,
    intake_deferral_logs: std::sync::Mutex<HashMap<TurnViewTarget, (&'static str, time::Instant)>>,
    next_start_attempt: AtomicU64,
    // Bounded history for late notifications. Cold cleanup preserves successful
    // intake reactions when the original view can no longer be loaded.
    recently_finalized: std::sync::Mutex<RecentlyFinalizedTargets>,
    #[cfg(any(test, feature = "test-support"))]
    test_http_reactions: std::sync::atomic::AtomicBool,
    #[cfg(any(test, feature = "test-support"))]
    test_recording_http: std::sync::OnceLock<Arc<serenity::Http>>,
    #[cfg(any(test, feature = "test-support"))]
    test_reaction_route: std::sync::OnceLock<reaction_hook_test_support::Route>,
    #[cfg(any(test, feature = "test-support"))]
    ops: Arc<std::sync::Mutex<Vec<TestReactionOp>>>,
    #[cfg(any(test, feature = "test-support"))]
    test_deliveries: Arc<std::sync::Mutex<std::collections::VecDeque<TurnViewDelivery>>>,
}

impl TurnViewReconciler {
    pub async fn note_turn_started(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        owner: TurnViewOwner,
        identity: TurnViewIdentity,
        source: &'static str,
    ) -> bool {
        self.note_turn_started_with_attempt(shared, target, owner, identity, source)
            .await
            .delivered()
    }

    pub async fn note_turn_started_with_attempt(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        owner: TurnViewOwner,
        identity: TurnViewIdentity,
        source: &'static str,
    ) -> TurnViewStartRecord {
        // The ⏳ line is written after the target lock is released.
        let (delivery, attempt) =
            crate::logging::intake_stage::after(self.note_state_delivery_with_attempt(
                shared,
                target,
                owner,
                identity,
                TurnViewState::Pending,
                source,
            ))
            .await;
        TurnViewStartRecord {
            delivered: delivery.delivered(),
            attempt,
        }
    }

    fn mint_start_attempt(&self) -> TurnStartAttempt {
        TurnStartAttempt(self.next_start_attempt.fetch_add(1, Ordering::Relaxed) + 1)
    }

    fn start_attempt_for(&self, desired: TurnViewState) -> Option<TurnStartAttempt> {
        (desired == TurnViewState::Pending).then(|| self.mint_start_attempt())
    }

    fn applied_target(
        owner: TurnViewOwner,
        applied: TurnViewState,
        identity: ResolvedIdentity,
        start_attempt: Option<TurnStartAttempt>,
    ) -> AppliedTarget {
        AppliedTarget {
            owner,
            applied,
            identity,
            start_attempt: (applied == TurnViewState::Pending)
                .then_some(start_attempt)
                .flatten(),
            early_accept: false,
            classifier_abort_attempt: None,
            legacy_queue_reactions: Vec::new(),
        }
    }

    fn update_matching_pending_attempt(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        owner: TurnViewOwner,
        current: &AppliedTarget,
        start_attempt: Option<TurnStartAttempt>,
        source: &'static str,
    ) -> Option<TurnStartAttempt> {
        let start_attempt = start_attempt?;
        let updated = AppliedTarget {
            owner,
            applied: TurnViewState::Pending,
            identity: current.identity.clone(),
            start_attempt: Some(start_attempt),
            early_accept: false,
            classifier_abort_attempt: None,
            legacy_queue_reactions: current.legacy_queue_reactions.clone(),
        };
        self.targets.insert(target, updated.clone());
        self.persist_target(target, &updated, shared, source);
        Some(start_attempt)
    }

    pub async fn note_queue_marker_added(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        owner: TurnViewOwner,
        identity: TurnViewIdentity,
        emoji: char,
        source: &'static str,
    ) -> bool {
        let Some(desired) = TurnViewState::from_queue_marker_emoji(emoji) else {
            tracing::warn!(
                channel_id = target.channel_id.get(),
                message = target.message_id.get(),
                target_kind = ?target.kind,
                emoji = %emoji,
                source,
                "turn view queue marker add ignored for unsupported emoji"
            );
            return false;
        };
        self.note_state(shared, target, owner, identity, desired, source)
            .await
    }

    pub(in crate::services::discord) async fn note_start_rolled_back_to_queued(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        owner: TurnViewOwner,
        start_attempt: TurnStartAttempt,
        source: &'static str,
    ) -> bool {
        crate::logging::intake_stage::after(self.note_start_rolled_back_to_queued_delivery(
            shared,
            target,
            owner,
            start_attempt,
            source,
        ))
        .await
        .delivered()
    }

    pub async fn note_queue_marker_removed(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        owner: TurnViewOwner,
        identity: TurnViewIdentity,
        emoji: char,
        source: &'static str,
    ) -> bool {
        self.note_queue_marker_removed_delivery(shared, target, owner, identity, emoji, source)
            .await
            .delivered()
    }

    pub async fn note_untracked_reaction_added(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        identity: TurnViewIdentity,
        emoji: char,
        source: &'static str,
    ) -> bool {
        self.note_untracked_reaction(shared, target, identity, emoji, true, source)
            .await
            .delivered()
    }

    async fn note_untracked_reaction(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        identity: TurnViewIdentity,
        emoji: char,
        add: bool,
        source: &'static str,
    ) -> TurnViewDelivery {
        if !super::reaction_lifecycle::is_real_discord_message_id(target.message_id) {
            tracing::debug!(
                channel_id = target.channel_id.get(),
                message = target.message_id.get(),
                target_kind = ?target.kind,
                emoji = %emoji,
                add,
                source,
                "turn view untracked reaction skipped for non-Discord/synthetic message id"
            );
            return TurnViewDelivery::Delivered;
        }

        let effect = async {
            let target_lock = self.target_lock(target);
            {
                let intake_message = if target.kind == TurnViewTargetKind::IntakeUserMessage && add
                {
                    target.message_id.get()
                } else {
                    0
                };
                let target_guard = crate::logging::intake_stage::lock_wait_for(
                    intake_message,
                    "reaction_target_lock",
                    target_lock.lock(),
                )
                .await;
                let resolved_identity =
                    match self.resolve_identity(shared, target.kind, identity, source) {
                        Some(identity) => identity,
                        None => return TurnViewDelivery::Failed,
                    };
                let delivery = self
                    .apply_reaction(shared, target, emoji, add, &resolved_identity, source)
                    .await;
                if !delivery.delivered() {
                    return delivery;
                }
                drop(target_guard);
            }
            if !self.targets.contains_key(&target) {
                self.prune_target_lock_if_idle(target);
            }
            TurnViewDelivery::Delivered
        };
        let observe = add && target.kind == TurnViewTargetKind::IntakeUserMessage;
        crate::logging::intake_stage::after_if(observe, effect).await
    }

    async fn note_start_rolled_back_to_queued_delivery(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        owner: TurnViewOwner,
        start_attempt: TurnStartAttempt,
        source: &'static str,
    ) -> TurnViewDelivery {
        if !super::reaction_lifecycle::is_real_discord_message_id(target.message_id) {
            tracing::debug!(
                channel_id = target.channel_id.get(),
                message = target.message_id.get(),
                target_kind = ?target.kind,
                source,
                "turn view start rollback skipped for non-Discord/synthetic message id"
            );
            return TurnViewDelivery::Delivered;
        }

        let target_lock = self.target_lock(target);
        let _target_guard = target_lock.lock().await;

        let current = self
            .targets
            .get(&target)
            .map(|entry| entry.clone())
            .or_else(|| self.load_persisted_target(target, shared, source));

        let Some(current) = current else {
            tracing::info!(
                channel_id = target.channel_id.get(),
                message = target.message_id.get(),
                target_kind = ?target.kind,
                source,
                "turn view start rollback ignored without current pending state"
            );
            return TurnViewDelivery::Delivered;
        };

        if current.owner != owner
            || current.applied != TurnViewState::Pending
            || current.start_attempt != Some(start_attempt)
        {
            tracing::info!(
                channel_id = target.channel_id.get(),
                message = target.message_id.get(),
                target_kind = ?target.kind,
                source,
                current_state = ?current.applied,
                current_generation = current.owner.generation,
                current_turn_id = %current.owner.turn_id,
                current_start_attempt = current.start_attempt.map(TurnStartAttempt::get),
                rollback_generation = owner.generation,
                rollback_turn_id = %owner.turn_id,
                rollback_start_attempt = start_attempt.get(),
                "turn view start rollback ignored because current state is not the matching pending start attempt"
            );
            if current.applied.terminal() {
                self.finalize_target_locked(target, &current, source, &target_lock);
            } else {
                self.targets.insert(target, current);
            }
            return TurnViewDelivery::Delivered;
        }

        let resolved_identity = current.identity.clone();
        let delivery = self
            .apply_diff(
                shared,
                target,
                TurnViewState::Pending,
                TurnViewState::Queued,
                &resolved_identity,
                source,
            )
            .await;
        if !delivery.delivered() {
            if matches!(delivery, TurnViewDelivery::FailedPermanent) {
                self.discard_target_locked(target, source, &target_lock);
            }
            return delivery;
        }

        let applied_target =
            Self::applied_target(owner, TurnViewState::Queued, resolved_identity, None);
        self.targets.insert(target, applied_target.clone());
        self.persist_target(target, &applied_target, shared, source);
        TurnViewDelivery::Delivered
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(in crate::services::discord) async fn note_turn_completed(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        owner: TurnViewOwner,
        identity: TurnViewIdentity,
        source: &'static str,
    ) -> bool {
        self.note_state(
            shared,
            target,
            owner,
            identity,
            TurnViewState::Completed,
            source,
        )
        .await
    }

    pub(in crate::services::discord) async fn note_turn_cleared(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        owner: TurnViewOwner,
        identity: TurnViewIdentity,
        source: &'static str,
    ) -> bool {
        self.note_state(shared, target, owner, identity, TurnViewState::None, source)
            .await
    }

    pub(in crate::services::discord) async fn note_turn_cleared_if_attempt_matches(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        owner: TurnViewOwner,
        identity: TurnViewIdentity,
        start_attempt: TurnStartAttempt,
        source: &'static str,
    ) -> bool {
        let (delivery, _) = self
            .note_state_delivery_with_clear_attempt_guard(
                shared,
                target,
                owner,
                identity,
                TurnViewState::None,
                Some(start_attempt),
                source,
            )
            .await;
        delivery.delivered()
    }

    async fn note_queue_marker_removed_delivery(
        &self,
        shared: &SharedData,
        target: TurnViewTarget,
        owner: TurnViewOwner,
        identity: TurnViewIdentity,
        emoji: char,
        source: &'static str,
    ) -> TurnViewDelivery {
        let expected_state = TurnViewState::from_queue_marker_emoji(emoji);
        if expected_state.is_none() && !['📬', '📥', '➕'].contains(&emoji) {
            tracing::warn!(
                channel_id = target.channel_id.get(),
                message = target.message_id.get(),
                target_kind = ?target.kind,
                emoji = %emoji,
                source,
                "turn view queue marker clear ignored for unsupported emoji"
            );
            return TurnViewDelivery::Delivered;
        }
        if !super::reaction_lifecycle::is_real_discord_message_id(target.message_id) {
            tracing::debug!(
                channel_id = target.channel_id.get(),
                message = target.message_id.get(),
                target_kind = ?target.kind,
                source,
                "turn view queued reaction clear skipped for non-Discord/synthetic message id"
            );
            return TurnViewDelivery::Delivered;
        }

        let target_lock = self.target_lock(target);
        let _target_guard = target_lock.lock().await;

        let current = self
            .targets
            .get(&target)
            .map(|entry| entry.clone())
            .or_else(|| self.load_persisted_target(target, shared, source));

        if let Some(current) = current.as_ref()
            && current.owner == owner
            && !current.legacy_queue_reactions.is_empty()
            && (expected_state.is_some() || current.legacy_queue_reactions.contains(&emoji))
        {
            let delivery = self
                .remove_legacy_queue_reactions(
                    shared,
                    target,
                    &current.legacy_queue_reactions,
                    &current.identity,
                    source,
                )
                .await;
            if delivery.delivered() || matches!(delivery, TurnViewDelivery::FailedPermanent) {
                self.discard_target_locked(target, source, &target_lock);
            }
            return delivery;
        }
        if emoji == '➕' {
            // Only a persisted legacy queue record can identify a removable plus.
            if let Some(current) = current {
                self.targets.insert(target, current);
            } else {
                self.finish_target_locked(target, source, &target_lock, true);
            }
            return TurnViewDelivery::Delivered;
        }
        if expected_state.is_none() && matches!(emoji, '📬' | '📥') {
            let resolved_identity = current
                .as_ref()
                .map(|entry| entry.identity.clone())
                .or_else(|| self.resolve_identity(shared, target.kind, identity, source));
            let Some(resolved_identity) = resolved_identity else {
                return TurnViewDelivery::Failed;
            };
            let delivery = self
                .apply_reaction(shared, target, emoji, false, &resolved_identity, source)
                .await;
            if let Some(current) = current {
                self.targets.insert(target, current);
            } else {
                self.finish_target_locked(target, source, &target_lock, true);
            }
            return delivery;
        }
        let Some(current) = current else {
            tracing::debug!(
                channel_id = target.channel_id.get(),
                message = target.message_id.get(),
                target_kind = ?target.kind,
                emoji = %emoji,
                source,
                "turn view queued reaction clear applying untracked fallback without queued state"
            );
            let Some(resolved_identity) =
                self.resolve_identity(shared, target.kind, identity, source)
            else {
                return TurnViewDelivery::Failed;
            };
            let delivery = self
                .apply_reaction(shared, target, emoji, false, &resolved_identity, source)
                .await;
            self.finish_target_locked(target, source, &target_lock, true);
            return delivery;
        };

        if Some(current.applied) != expected_state
            && !(emoji == queue_reactions::QUEUE_STANDALONE_PENDING_REACTION
                && current.applied == TurnViewState::QueuedMerged)
        {
            tracing::debug!(
                channel_id = target.channel_id.get(),
                message = target.message_id.get(),
                target_kind = ?target.kind,
                emoji = %emoji,
                source,
                current_state = ?current.applied,
                "turn view queued reaction clear ignored because target has a different queue marker"
            );
            if current.applied.terminal() {
                self.finalize_target_locked(target, &current, source, &target_lock);
            } else {
                self.targets.insert(target, current);
            }
            return TurnViewDelivery::Delivered;
        }

        if current.owner != owner {
            tracing::debug!(
                channel_id = target.channel_id.get(),
                message = target.message_id.get(),
                target_kind = ?target.kind,
                source,
                current_generation = current.owner.generation,
                current_turn_id = %current.owner.turn_id,
                cancel_generation = owner.generation,
                cancel_turn_id = %owner.turn_id,
                "turn view queued reaction clear ignored for non-matching queued generation"
            );
            self.targets.insert(target, current);
            return TurnViewDelivery::Delivered;
        }

        let resolved_identity = current.identity.clone();
        let delivery = self
            .apply_diff(
                shared,
                target,
                current.applied,
                TurnViewState::None,
                &resolved_identity,
                source,
            )
            .await;
        if delivery.delivered() || matches!(delivery, TurnViewDelivery::FailedPermanent) {
            self.discard_target_locked(target, source, &target_lock);
        }
        delivery
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) use reaction_hook_test_support::TestReactionOp;

#[cfg(any(test, feature = "test-support"))]
impl TurnViewReconciler {
    /// Opt only this reconciler into real REST requests against a test HTTP client.
    pub fn enable_test_http_reactions(&self) {
        self.test_http_reactions.store(true, Ordering::Relaxed);
    }

    pub fn with_test_deliveries(deliveries: Vec<TurnViewDelivery>) -> Self {
        let reconciler = Self::default();
        reconciler
            .test_deliveries
            .lock()
            .expect("turn view test delivery lock")
            .extend(deliveries);
        reconciler
    }

    pub fn target_lock_count(&self, target: TurnViewTarget) -> usize {
        usize::from(
            self.target_locks
                .lock()
                .expect("turn view target lock registry")
                .contains_key(&target),
        )
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[test]
fn http_reaction_opt_in_is_instance_local_and_defaults_off() {
    let enabled = TurnViewReconciler::default();
    let untouched = TurnViewReconciler::default();
    assert!(!enabled.test_http_reactions.load(Ordering::Relaxed));
    enabled.enable_test_http_reactions();
    assert!(enabled.test_http_reactions.load(Ordering::Relaxed));
    assert!(!untouched.test_http_reactions.load(Ordering::Relaxed));
}

#[cfg(test)]
mod intake_tests {
    use super::*;

    #[tokio::test]
    async fn intake_completion_replaces_hourglass_once_for_started_generation() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let reconciler = &shared.turn_view_reconciler;
        let channel_id = ChannelId::new(100_000_000_000_001);
        let message_id = MessageId::new(100_000_000_008_705);
        let generation = 7;
        let target = TurnViewTarget::intake_user_message(channel_id, message_id);
        let owner = TurnViewOwner::for_message(channel_id, message_id, generation);
        let identity = TurnViewIdentity::Test("intake-a");
        assert!(
            reconciler
                .note_turn_started(&shared, target, owner, identity.clone(), "test")
                .await
        );
        assert!(
            api::note_intake_turn_state(
                &shared,
                channel_id,
                message_id,
                generation,
                identity,
                TurnViewState::Completed,
                "test",
            )
            .await
        );

        assert_eq!(
            reconciler.ops(),
            [('⏳', true), ('⏳', false), ('✅', true)].map(|(emoji, add)| TestReactionOp {
                target,
                emoji,
                add,
                identity: "intake-a".into(),
            })
        );
        assert_eq!(
            reconciler.recently_finalized_state(target, generation),
            Some(TurnViewState::Completed)
        );
        assert_eq!(
            reconciler.recently_finalized_state(target, generation + 1),
            None
        );
    }
}
