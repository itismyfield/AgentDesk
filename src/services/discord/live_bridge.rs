use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, Weak};
use std::time::Duration;

use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};

use super::SharedData;
use super::idle_relay_drift::{DriftState, decide_drift_warn};
use super::inflight::InflightTurnState;
use super::queue_dispatch::busy_followup_retry::requeue_inflight_for_followup_retry;
use crate::services::provider::{CancelToken, ProviderKind};
use poise::serenity_prelude::ChannelId;

type Key = (PathBuf, String, u64);
static SLOTS: LazyLock<Mutex<HashMap<Key, Weak<Slot>>>> = LazyLock::new(Mutex::default);
pub const START_WAIT: Duration = Duration::from_secs(5);
const RECOVERY_RELEASE: u8 = 1;
const FOREIGN_ROW_RELEASE: u8 = 2;

pub struct Slot {
    identity: (String, u64),
    deferred: Mutex<Option<DriftState>>,
    pub gate: Arc<RwLock<()>>,
    originals: Mutex<Vec<Weak<OriginalRegistration>>>,
    queue_waiting: AtomicU8,
}

impl Slot {
    fn clear_deferred(&self) {
        let mut deferred = self.deferred.lock().unwrap_or_else(|e| e.into_inner());
        if deferred.take().is_some() {
            tracing::info!(
                channel_id = self.identity.1,
                provider = self.identity.0,
                "live_original_bridge_deferral_cleared"
            );
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.clear_deferred();
    }
}

pub struct OriginalRegistration {
    _permit: OwnedRwLockReadGuard<()>,
    _slot: Arc<Slot>,
    cancel: Weak<CancelToken>,
    waited_for_recovery: bool,
}

pub struct RecoveryRegistration {
    _slot: Option<Arc<Slot>>,
    _permit: Option<OwnedRwLockWriteGuard<()>>,
}

tokio::task_local! {
    static SCOPED_GUARDS: GuardConfig;
}

#[derive(Default)]
struct GuardConfig {
    codex: OnceLock<bool>,
    claude: OnceLock<bool>,
}

impl GuardConfig {
    fn registers(&self, provider: &ProviderKind) -> bool {
        let from_env =
            |cell: &OnceLock<bool>, key| *cell.get_or_init(|| crate::utils::env_flag(key, true));
        match provider {
            ProviderKind::Codex => from_env(&self.codex, "AGENTDESK_CODEX_LIVE_BRIDGE_GUARD"),
            ProviderKind::Claude => from_env(&self.claude, "AGENTDESK_CLAUDE_LIVE_BRIDGE_GUARD"),
            _ => false,
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub async fn with_fresh_guard_config<T>(future: impl Future<Output = T>) -> T {
    SCOPED_GUARDS.scope(GuardConfig::default(), future).await
}

fn registers(provider: &ProviderKind) -> bool {
    static PROCESS: LazyLock<GuardConfig> = LazyLock::new(GuardConfig::default);
    SCOPED_GUARDS
        .try_with(|config| config.registers(provider))
        .unwrap_or_else(|_| PROCESS.registers(provider))
}

fn key(provider: &ProviderKind, channel_id: u64) -> Key {
    let root = super::inflight::inflight_runtime_root().unwrap_or_default();
    let mut ancestor = root.as_path();
    let mut missing = Vec::new();
    let root = loop {
        if let Ok(mut canonical) = ancestor.canonicalize() {
            for component in missing.iter().rev() {
                canonical.push(component);
            }
            break canonical;
        }
        let Some(component) = ancestor.file_name() else {
            break root.clone();
        };
        missing.push(component.to_owned());
        let Some(parent) = ancestor.parent() else {
            break root.clone();
        };
        ancestor = parent;
    };
    (root, provider.as_str().to_owned(), channel_id)
}

pub fn slot(provider: &ProviderKind, channel_id: u64) -> Arc<Slot> {
    let key = key(provider, channel_id);
    let mut slots = SLOTS.lock().unwrap_or_else(|error| error.into_inner());
    slots.retain(|_, slot| slot.strong_count() > 0);
    let slot = slots.entry(key).or_default();
    if let Some(slot) = slot.upgrade() {
        return slot;
    }
    let new = Arc::new(Slot {
        identity: (provider.as_str().to_owned(), channel_id),
        deferred: Mutex::default(),
        gate: Arc::new(RwLock::new(())),
        originals: Mutex::default(),
        queue_waiting: AtomicU8::new(0),
    });
    *slot = Arc::downgrade(&new);
    new
}

pub fn is_live(provider: &ProviderKind, channel_id: u64) -> bool {
    if !registers(provider) {
        return false;
    }
    let slot = slot(provider, channel_id);
    let mut originals = slot
        .originals
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    originals.retain(|original| original.strong_count() > 0);
    !originals.is_empty()
}

pub fn retain_original(
    provider: &ProviderKind,
    channel_id: u64,
    cancel: &Arc<CancelToken>,
) -> Option<Arc<OriginalRegistration>> {
    if !registers(provider) {
        return None;
    }
    let slot = slot(provider, channel_id);
    let originals = slot
        .originals
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    originals.iter().filter_map(Weak::upgrade).find(|original| {
        original
            .cancel
            .upgrade()
            .is_some_and(|owner| Arc::ptr_eq(&owner, cancel))
    })
}

pub async fn register_original(
    provider: &ProviderKind,
    channel_id: u64,
    cancel: &Arc<CancelToken>,
) -> Result<Option<Arc<OriginalRegistration>>, ()> {
    if !registers(provider) {
        return Ok(None);
    }
    let slot = slot(provider, channel_id);
    let (permit, waited_for_recovery) = match slot.gate.clone().try_read_owned() {
        Ok(permit) => (permit, false),
        Err(_) => (
            tokio::time::timeout(START_WAIT, slot.gate.clone().read_owned())
                .await
                .map_err(|_| ())?,
            true,
        ),
    };
    let original = Arc::new(OriginalRegistration {
        _permit: permit,
        _slot: slot.clone(),
        cancel: Arc::downgrade(cancel),
        waited_for_recovery,
    });
    slot.originals
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push(Arc::downgrade(&original));
    Ok(Some(original))
}

// Register before exposing the row; a recovery already in progress gets a bounded wait.
pub async fn register_or_requeue(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &InflightTurnState,
    cancel: &Arc<CancelToken>,
) -> Result<Option<Arc<OriginalRegistration>>, bool> {
    register_for_turn(shared, provider, state, cancel, true).await
}

pub async fn register_without_requeue(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &InflightTurnState,
    cancel: &Arc<CancelToken>,
) -> Result<Option<Arc<OriginalRegistration>>, bool> {
    register_for_turn(shared, provider, state, cancel, false).await
}

async fn register_for_turn(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &InflightTurnState,
    cancel: &Arc<CancelToken>,
    requeue_on_deferral: bool,
) -> Result<Option<Arc<OriginalRegistration>>, bool> {
    let registration = register_original(provider, state.channel_id, cancel).await;
    let registration = match registration {
        Ok(Some(original)) if original.waited_for_recovery => {
            let snapshot = super::mailbox_snapshot(shared, ChannelId::new(state.channel_id)).await;
            if snapshot
                .cancel_token
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, cancel))
                && snapshot.active_user_message_id.map(|id| id.get()) == Some(state.user_msg_id)
            {
                Ok(Some(original))
            } else {
                Err(())
            }
        }
        other => other,
    };
    match registration {
        Ok(registration) => Ok(registration),
        Err(()) => {
            let reason = "original_bridge_start_deferred";
            let queued =
                defer_unstarted_turn(shared, provider, state, cancel, requeue_on_deferral, reason)
                    .await;
            if queued {
                let channel = ChannelId::new(state.channel_id);
                let slot = slot(provider, state.channel_id);
                let gate = slot.gate.clone();
                wake_after(
                    shared,
                    provider,
                    channel,
                    slot,
                    RECOVERY_RELEASE,
                    reason,
                    async move {
                        drop(gate.read_owned().await);
                    },
                );
            }
            Err(queued)
        }
    }
}

pub fn wake_after_foreign_row(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) {
    match super::inflight::row_removed::watch(provider, channel.get()) {
        Ok(watch) => {
            wake_after(
                shared,
                provider,
                channel,
                slot(provider, channel.get()),
                FOREIGN_ROW_RELEASE,
                "foreign_row_start_deferred",
                async move {
                    if let Some(watch) = watch {
                        watch.removed().await;
                    }
                },
            );
        }
        Err(error) => {
            tracing::warn!(channel_id = channel.get(), %error, "foreign inflight row release not observable")
        }
    }
}

fn wake_after(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    slot: Arc<Slot>,
    source: u8,
    reason: &'static str,
    held: impl Future<Output = ()> + Send + 'static,
) {
    if slot.queue_waiting.fetch_or(source, Ordering::AcqRel) & source != 0 {
        return;
    }
    let (owner, provider) = (Arc::downgrade(shared), provider.clone());
    super::task_supervisor::spawn_observed("unstarted_turn_source_release", async move {
        held.await;
        slot.queue_waiting.fetch_and(!source, Ordering::AcqRel);
        if let Some(shared) = owner.upgrade() {
            super::schedule_deferred_idle_queue_kickoff_immediate(
                shared, provider, channel, reason,
            );
        }
    });
}

pub async fn defer_unstarted_turn(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &InflightTurnState,
    cancel: &Arc<CancelToken>,
    requeue: bool,
    reason: &'static str,
) -> bool {
    let channel = ChannelId::new(state.channel_id);
    let requeue = requeue && !state.silent_turn && state.delivery_bot.is_none();
    // A busy-turn injection must see the claim or the requeued prompt, never the gap between.
    let transition = if requeue {
        fence_handback(shared, channel).await
    } else {
        None
    };
    let finish = super::mailbox_finish::mailbox_finish_turn_if_matches_episode_started_before_with_actor_without_completion(
        shared, provider, channel, poise::serenity_prelude::MessageId::new(state.user_msg_id),
        state.turn_nonce.clone(), std::time::Instant::now(), Some(cancel.clone()),
    ).await;
    if let Some(removed) = finish.removed_token {
        removed.mark_completion_cleanup();
        removed
            .cancelled
            .store(true, std::sync::atomic::Ordering::Relaxed);
        super::saturating_decrement_global_active(shared);
    }
    if !requeue {
        tracing::warn!(
            channel_id = state.channel_id,
            provider = provider.as_str(),
            accepted = false,
            "{reason}"
        );
        return false;
    }
    #[cfg(any(test, feature = "test-support"))]
    handback_gap::pause(channel).await;
    let queued = requeue_inflight_for_followup_retry(shared, provider, channel, state).await;
    #[cfg(any(test, feature = "test-support"))]
    let queued = {
        let mut queued = queued;
        handback_gap::memory_ack_on_persistence_failure(channel, &mut queued);
        queued
    };
    drop(transition);
    tracing::warn!(
        channel_id = state.channel_id,
        provider = provider.as_str(),
        accepted = queued.enqueued,
        "{reason}"
    );
    queued.persistence_error.is_none()
        && (queued.enqueued
            || queued.merged
            || matches!(
                queued.refusal_reason,
                Some(
                    crate::services::turn_orchestrator::EnqueueRefusalReason::SourceIdAlreadyQueued
                        | crate::services::turn_orchestrator::EnqueueRefusalReason::LastItemDedup
                )
            ))
}

pub fn try_recovery(provider: &ProviderKind, channel_id: u64) -> Result<RecoveryRegistration, ()> {
    if !matches!(provider, ProviderKind::Codex) || !registers(provider) {
        return Ok(RecoveryRegistration {
            _slot: None,
            _permit: None,
        });
    }
    let slot = slot(provider, channel_id);
    let permit = slot.gate.clone().try_write_owned().map_err(|_| {
        let now = tokio::time::Instant::now().into_std();
        let mut deferred = slot.deferred.lock().unwrap_or_else(|e| e.into_inner());
        let decision = decide_drift_warn(
            deferred.get_or_insert_with(|| DriftState::new(now)),
            now,
            Duration::from_secs(600),
        );
        if decision.emit {
            tracing::info!(
                channel_id,
                provider = provider.as_str(),
                since_previous_log_secs = decision.since_previous_log_secs,
                "live_original_bridge_deferred (suppressed {} times since previous log)",
                decision.suppressed_count
            );
        }
    })?;
    slot.clear_deferred();
    Ok(RecoveryRegistration {
        _slot: Some(slot),
        _permit: Some(permit),
    })
}

impl RecoveryRegistration {
    pub fn is_guarded(&self) -> bool {
        self._permit.is_some()
    }
}

/// The bounded wait fails open: a handback that cannot take the transition keeps its old order.
async fn fence_handback(
    shared: &SharedData,
    channel: ChannelId,
) -> Option<tokio::sync::OwnedMutexGuard<()>> {
    let guard = shared.session_transition_locks.acquire(channel).await.ok();
    if guard.is_none() {
        tracing::warn!(
            channel_id = channel.get(),
            "session transition stayed busy; claim handback runs unfenced"
        );
    }
    guard
}

/// Stops one channel's handback between its claim release and its front requeue.
#[cfg(any(test, feature = "test-support"))]
pub mod handback_gap {
    use std::collections::{HashMap, HashSet};
    use std::sync::{Arc, Mutex};

    use poise::serenity_prelude::ChannelId;
    use tokio::sync::Notify;

    type Gap = (Arc<Notify>, Arc<Notify>);
    static GAPS: Mutex<Option<HashMap<u64, Gap>>> = Mutex::new(None);
    static MEMORY_ACKS: Mutex<Option<HashSet<u64>>> = Mutex::new(None);

    pub fn arm_memory_ack_on_persistence_failure(channel: u64) {
        MEMORY_ACKS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(HashSet::new)
            .insert(channel);
    }

    pub(super) fn memory_ack_on_persistence_failure(
        channel: ChannelId,
        queued: &mut super::super::MailboxEnqueueOutcome,
    ) {
        let armed = MEMORY_ACKS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .is_some_and(|channels| channels.remove(&channel.get()));
        if armed && queued.persistence_error.is_some() {
            queued.enqueued = true;
        }
    }

    /// Returns (reached, resume) for the channel's next handback.
    pub fn arm(channel: u64) -> Gap {
        let gap = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let mut gaps = GAPS.lock().unwrap_or_else(|e| e.into_inner());
        gaps.get_or_insert_with(HashMap::new)
            .insert(channel, gap.clone());
        gap
    }

    pub(super) async fn pause(channel: ChannelId) {
        let gap = {
            let mut gaps = GAPS.lock().unwrap_or_else(|e| e.into_inner());
            gaps.as_mut().and_then(|gaps| gaps.remove(&channel.get()))
        };
        if let Some((reached, resume)) = gap {
            reached.notify_one();
            resume.notified().await;
        }
    }
}

#[cfg(all(unix, any(test, feature = "test-support")))]
pub async fn registered_original_for_test(
    channel: u64,
) -> (Arc<CancelToken>, Arc<OriginalRegistration>) {
    let token = Arc::new(CancelToken::new());
    let original = register_original(&ProviderKind::Codex, channel, &token)
        .await
        .unwrap()
        .unwrap();
    (token, original)
}

#[cfg(all(test, unix))]
#[path = "live_bridge/log_flood_tests.rs"]
pub(super) mod log_flood_tests;
