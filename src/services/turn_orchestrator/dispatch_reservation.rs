use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use poise::serenity_prelude as serenity;
use serenity::{ChannelId, MessageId};

use super::active_source_dedup::{
    purge_sources_from_queue, strip_source_message_id_from_intervention,
};
use super::pending_queue_persistence::{
    load_channel_pending_dispatch_marker, load_channel_pending_queue_checked,
    pending_queue_file_path, remove_channel_pending_dispatch_marker,
};
use super::{
    ChannelMailboxState, DispatchLease, HydratePendingQueueResult, Intervention, InterventionMode,
    QueuePersistenceContext, RequeueInterventionResult, RestartDrainResult, TakeNextSoftResult,
    persist_queue, persist_queue_or_restore,
};

pub(super) mod held_settle;

/// Marks an error that came from reading or parsing a channel's pending queue file.
const QUEUE_UNREAD: &str = "pending queue unread: ";

pub(super) fn queue_unread(error: String) -> String {
    format!("{QUEUE_UNREAD}{error}")
}

/// Whether `error` is a pending queue file that could not be read or parsed.
pub fn is_queue_unread(error: &str) -> bool {
    error.starts_with(QUEUE_UNREAD)
}

pub const PENDING_USER_DISPATCH_LEASE_ORPHAN_AFTER: Duration = Duration::from_secs(10);
pub const VALVE_CLEARED_DISPATCH_MARKER_GRACE: Duration = Duration::from_secs(600);

pub(super) fn set_pending_user_dispatch(
    state: &mut ChannelMailboxState,
    message_id: MessageId,
    source_message_ids: &[MessageId],
    on_drop: super::DispatchReleased,
    wake: super::QueueWake,
) -> Arc<DispatchLease> {
    let sources = source_message_ids
        .iter()
        .copied()
        .chain([message_id])
        .collect();
    let lease = DispatchLease::new(state.remint_fence.clone(), sources, on_drop);
    state.pending_user_dispatch = Some(message_id);
    // #5191: carry the merged head's absorbed ids through the dequeue→claim
    // window. `queued_message_ids()` unions primary + sources while the entry
    // is queued; the reservation must preserve that same union or the catch-up
    // scan re-recovers an absorbed id and runs its content a second time.
    state.pending_user_dispatch_source_ids = source_message_ids.to_vec();
    state.pending_user_dispatch_since = Some(Instant::now());
    state.pending_user_dispatch_wake = Some(wake);
    state.pending_user_dispatch_lease = Some(Arc::downgrade(&lease));
    state.pending_user_dispatch_persistence = state.last_persistence.clone();
    state.pending_user_dispatch_consumed = false;
    // Only reached after this head's marker was written, so the marker file is this actor's own.
    if let Some(persistence) = &state.last_persistence {
        let namespace = super::remint_fence::namespace(persistence);
        state.remint_fence.trust_marker(&namespace);
    }
    lease
}

fn queue_trusted(state: &ChannelMailboxState, persistence: &QueuePersistenceContext) -> bool {
    let namespace = super::remint_fence::namespace(persistence);
    state.remint_fence.trusts_queue(&namespace)
}

/// A marker a clear could not remove is never read back as live input.
fn marker_trusted(state: &ChannelMailboxState, persistence: &QueuePersistenceContext) -> bool {
    let namespace = super::remint_fence::namespace(persistence);
    state.remint_fence.trusts_marker(&namespace)
}

pub(super) fn clear_pending_user_dispatch(state: &mut ChannelMailboxState) -> Option<MessageId> {
    let cleared = state.pending_user_dispatch.take();
    state.pending_user_dispatch_source_ids.clear();
    state.pending_user_dispatch_since = None;
    state.pending_user_dispatch_wake = None;
    state.pending_user_dispatch_lease = None;
    state.pending_user_dispatch_persistence = None;
    state.pending_user_dispatch_consumed = false;
    cleared
}

/// #5937 — a `UserOrAgent` claim retires the dequeue→claim reservation only
/// when the claim IS that reservation. An unrelated claim (a healing turn, say)
/// must leave it standing, or the head it covers loses its place in the inbound
/// order. The durable marker is id-matched on its own and always reconciled.
pub(super) fn settle_pending_dispatch_on_claim(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    user_message_id: MessageId,
) {
    if state.pending_user_dispatch == Some(user_message_id)
        || state
            .pending_user_dispatch_source_ids
            .contains(&user_message_id)
    {
        // #6035: the reservation's other ids now run inside this turn.
        let reserved = state.pending_user_dispatch.into_iter();
        state.active_absorbed_source_ids = reserved
            .chain(state.pending_user_dispatch_source_ids.iter().copied())
            .filter(|id| *id != user_message_id)
            .collect();
        let reserved = state.pending_user_dispatch.unwrap_or(user_message_id);
        let _ = abandon_pending_dispatch_reservation(state, channel_id, reserved, "try_start_turn");
    } else {
        let _ = consume_pending_dispatch_marker_if_matches(
            state,
            channel_id,
            user_message_id,
            "try_start_turn",
        );
    }
}

fn clear_pending_user_dispatch_if_matches(
    state: &mut ChannelMailboxState,
    message_id: MessageId,
) -> bool {
    if state.pending_user_dispatch != Some(message_id) {
        return false;
    }
    clear_pending_user_dispatch(state);
    true
}

pub(super) fn record_valve_cleared_pending_dispatch(
    state: &mut ChannelMailboxState,
    message_id: MessageId,
) {
    state.recently_valve_cleared_dispatch = Some((message_id, Instant::now()));
}

pub(super) fn clear_recently_valve_cleared_dispatch_if_matches(
    state: &mut ChannelMailboxState,
    message_id: MessageId,
) {
    if state
        .recently_valve_cleared_dispatch
        .is_some_and(|(cleared_id, _)| cleared_id == message_id)
    {
        state.recently_valve_cleared_dispatch = None;
    }
}

fn marker_recently_valve_cleared(state: &ChannelMailboxState, marker_id: MessageId) -> bool {
    state
        .recently_valve_cleared_dispatch
        .is_some_and(|(cleared_id, cleared_at)| {
            cleared_id == marker_id && cleared_at.elapsed() < VALVE_CLEARED_DISPATCH_MARKER_GRACE
        })
}

fn queued_intervention_contains_message_id(queue: &[Intervention], message_id: MessageId) -> bool {
    queue
        .iter()
        .any(|item| intervention_dedup_ids(item).contains(&message_id))
}

pub(super) fn delete_pending_dispatch_marker_with_persistence(
    persistence: &QueuePersistenceContext,
    channel_id: ChannelId,
    operation: &str,
) -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if take_marker_removal_fault(channel_id) {
        tracing::warn!(
            operation,
            "injected pending dispatch marker removal failure"
        );
        return false;
    }
    if let Err(error) = remove_channel_pending_dispatch_marker(
        &persistence.provider,
        &persistence.token_hash,
        channel_id,
    ) {
        tracing::warn!(
            operation,
            provider = persistence.provider.as_str(),
            token_hash = %persistence.token_hash,
            channel_id = channel_id.get(),
            error = %error,
            "failed to remove pending dispatch marker"
        );
        return false;
    }
    true
}

#[cfg(any(test, feature = "test-support"))]
static MARKER_REMOVAL_FAULTS: std::sync::Mutex<Vec<ChannelId>> = std::sync::Mutex::new(Vec::new());

#[cfg(any(test, feature = "test-support"))]
fn take_marker_removal_fault(channel: ChannelId) -> bool {
    let mut armed = MARKER_REMOVAL_FAULTS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let index = armed.iter().position(|armed| *armed == channel);
    index.map(|index| armed.remove(index)).is_some()
}

#[cfg(any(test, feature = "test-support"))]
impl super::ChannelMailboxRegistry {
    /// Test-only: the channel's next settled-marker removal fails and leaves the marker on disk.
    pub fn fail_next_marker_settle(channel: ChannelId) {
        let mut armed = MARKER_REMOVAL_FAULTS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        armed.push(channel);
    }
}

pub(super) fn consume_pending_dispatch_marker_if_matches(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    user_message_id: MessageId,
    operation: &str,
) -> bool {
    let persistence = if state.pending_user_dispatch == Some(user_message_id) {
        state.pending_user_dispatch_persistence.as_ref()
    } else {
        state.last_persistence.as_ref()
    };
    let Some(persistence) = persistence else {
        return true;
    };
    use super::pending_queue_persistence::load_channel_pending_dispatch_marker_checked;
    match load_channel_pending_dispatch_marker_checked(
        &persistence.provider,
        &persistence.token_hash,
        channel_id,
    ) {
        Ok(Some((marker, _))) if marker.message_id == user_message_id => {
            if !delete_pending_dispatch_marker_with_persistence(persistence, channel_id, operation)
            {
                return false;
            }
            clear_recently_valve_cleared_dispatch_if_matches(state, user_message_id);
            true
        }
        Ok(_) => true,
        Err(error) => {
            tracing::warn!(%channel_id, operation, %error, "pending dispatch marker unreadable");
            false
        }
    }
}

pub(super) fn abandon_pending_dispatch_reservation(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    user_message_id: MessageId,
    operation: &str,
) -> bool {
    if state.pending_user_dispatch == Some(user_message_id) {
        state.pending_user_dispatch_consumed = true;
    }
    if !consume_pending_dispatch_marker_if_matches(state, channel_id, user_message_id, operation) {
        return false;
    }
    clear_pending_user_dispatch_if_matches(state, user_message_id);
    true
}

impl ChannelMailboxState {
    pub(super) fn wake_after_release(&mut self, release: impl FnOnce(&mut Self) -> bool) -> bool {
        let wake = self.pending_user_dispatch_wake.take();
        if !release(self) {
            self.pending_user_dispatch_wake = wake;
            return false;
        }
        if !self.intervention_queue.is_empty()
            && let Some(wake) = wake
        {
            wake();
        }
        true
    }
}

pub(super) fn settle_once_at_expiry(
    reserved_at: Instant,
    lease: std::sync::Weak<DispatchLease>,
    mailbox: tokio::sync::mpsc::WeakUnboundedSender<super::ChannelMailboxMsg>,
) {
    let expires = reserved_at + PENDING_USER_DISPATCH_LEASE_ORPHAN_AFTER;
    tokio::spawn(async move {
        tokio::time::sleep_until(expires.into()).await;
        if let Some(sender) = mailbox.upgrade() {
            let _ = sender.send(super::ChannelMailboxMsg::DispatchDropped(lease, None));
        }
    });
}

pub(super) fn release_unclaimed(state: &mut ChannelMailboxState, channel_id: ChannelId) -> bool {
    let Some(message) = state.pending_user_dispatch else {
        return false;
    };
    let operation = "dispatch_lease_dropped";
    if !state.pending_user_dispatch_consumed {
        let Some(persistence) = state.pending_user_dispatch_persistence.clone() else {
            return false;
        };
        if absorb_disk_queue_error(state, channel_id, &persistence).is_some() {
            return false;
        }
        use super::pending_queue_persistence::load_channel_pending_dispatch_marker_checked;
        match load_channel_pending_dispatch_marker_checked(
            &persistence.provider,
            &persistence.token_hash,
            channel_id,
        ) {
            Ok(Some((marker, over))) if marker.message_id == message => {
                let restored = merge_pending_dispatch_marker_into_state(
                    state,
                    channel_id,
                    marker,
                    persistence,
                    over,
                    operation,
                    false,
                );
                if restored.persistence_error.is_some() {
                    return false;
                }
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(%channel_id, %error, "dispatch lease release kept unreadable marker");
                return false;
            }
        }
    }
    abandon_pending_dispatch_reservation(state, channel_id, message, operation)
}

pub(super) fn clear_stale_pending_dispatch_reservation(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
) -> Option<MessageId> {
    let reserved_id = state.pending_user_dispatch?;
    (pending_dispatch_lease_is_orphaned(state) && release_unclaimed(state, channel_id))
        .then_some(reserved_id)
}

pub(super) fn pending_dispatch_lease_is_orphaned(state: &ChannelMailboxState) -> bool {
    let Some(stored_lease) = state.pending_user_dispatch_lease.as_ref() else {
        return false;
    };
    let reservation_age = state
        .pending_user_dispatch_since
        .map(|since| since.elapsed())
        .unwrap_or_default();
    state.pending_user_dispatch.is_some()
        && state.cancel_token.is_none()
        && stored_lease.strong_count() == 0
        && reservation_age >= PENDING_USER_DISPATCH_LEASE_ORPHAN_AFTER
}

fn intervention_dedup_ids(item: &Intervention) -> Vec<MessageId> {
    let mut ids: Vec<MessageId> = item.source_message_ids.clone();
    if !ids.contains(&item.message_id) {
        ids.push(item.message_id);
    }
    ids
}

mod restore_snapshot;
pub(super) use restore_snapshot::hydrate_pending_queue_into_state;

pub(super) fn merge_pending_dispatch_marker_into_state(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    marker: Intervention,
    persistence: QueuePersistenceContext,
    restored_override: Option<ChannelId>,
    operation: &'static str,
    retire: bool,
) -> HydratePendingQueueResult {
    state.last_persistence = Some(persistence.clone());
    if !marker_trusted(state, &persistence) || super::clear_fence::refuses(state, &marker) {
        return HydratePendingQueueResult {
            absorbed: 0,
            queue_len_after: state.intervention_queue.len(),
            restored_override,
            persistence_error: None,
        };
    }
    let marker_id = marker.message_id;
    let marker_ids = intervention_dedup_ids(&marker);
    let marker_already_present = marker_ids.iter().all(|id| {
        queued_intervention_contains_message_id(&state.intervention_queue, *id)
            || state.active_user_message_id == Some(*id)
    });
    if marker_already_present {
        if retire {
            delete_pending_dispatch_marker_with_persistence(&persistence, channel_id, operation);
            clear_recently_valve_cleared_dispatch_if_matches(state, marker_id);
        }
        return HydratePendingQueueResult {
            absorbed: 0,
            queue_len_after: state.intervention_queue.len(),
            restored_override,
            persistence_error: None,
        };
    }
    if marker_recently_valve_cleared(state, marker_id) {
        return HydratePendingQueueResult {
            absorbed: 0,
            queue_len_after: state.intervention_queue.len(),
            restored_override,
            persistence_error: None,
        };
    }

    let previous_queue = state.intervention_queue.clone();
    state.intervention_queue.insert(0, marker);
    if let Err(error) =
        persist_queue_or_restore(state, channel_id, &persistence, previous_queue, operation)
    {
        return HydratePendingQueueResult {
            absorbed: 0,
            queue_len_after: state.intervention_queue.len(),
            restored_override,
            persistence_error: Some(error),
        };
    }
    if retire {
        delete_pending_dispatch_marker_with_persistence(&persistence, channel_id, operation);
        clear_recently_valve_cleared_dispatch_if_matches(state, marker_id);
    }
    HydratePendingQueueResult {
        absorbed: 1,
        queue_len_after: state.intervention_queue.len(),
        restored_override,
        persistence_error: None,
    }
}

/// Absorbs the disk queue before an arm rewrites the whole file, so a disk-only backlog is kept;
/// a failed read comes back as `persistence_error` and the caller stops before its write.
pub(super) fn absorb_disk_queue(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    persistence: &QueuePersistenceContext,
) -> HydratePendingQueueResult {
    let loaded = super::queued_head::adopt(state, channel_id, persistence)
        .and_then(|()| load_trusted_queue(state, channel_id, persistence));
    let (items, over) = match loaded {
        Ok(loaded) => loaded,
        Err(error) => {
            tracing::error!(channel_id = channel_id.get(), error = %error, "pending queue read failed");
            return HydratePendingQueueResult {
                absorbed: 0,
                queue_len_after: state.intervention_queue.len(),
                restored_override: None,
                persistence_error: Some(error),
            };
        }
    };
    let mut persistence = persistence.clone();
    persistence.dispatch_role_override =
        persistence.dispatch_role_override.or(over.map(|c| c.get()));
    hydrate_pending_queue_into_state(state, channel_id, items, persistence, over)
}

/// Merges boot-restored items, keeping only the sources the queue file holds in this actor step;
/// an unreadable file merges nothing and reports its error, so the file stays for a later read.
pub(super) fn merge_restored_queue_items(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    mut items: Vec<Intervention>,
    persistence: QueuePersistenceContext,
) -> HydratePendingQueueResult {
    let loaded = super::queued_head::adopt(state, channel_id, &persistence)
        .and_then(|()| load_trusted_queue(state, channel_id, &persistence));
    let held: HashSet<MessageId> = match loaded {
        Ok((disk, _)) => disk.iter().flat_map(intervention_dedup_ids).collect(),
        Err(error) => {
            return HydratePendingQueueResult {
                queue_len_after: state.intervention_queue.len(),
                persistence_error: Some(error),
                ..Default::default()
            };
        }
    };
    let _ = purge_sources_from_queue(&mut items, |_, id| !held.contains(&id));
    hydrate_pending_queue_into_state(state, channel_id, items, persistence, None)
}

/// The disk queue, or an empty one when a clear could not rewrite the file.
fn load_trusted_queue(
    state: &ChannelMailboxState,
    channel_id: ChannelId,
    persistence: &QueuePersistenceContext,
) -> Result<(Vec<Intervention>, Option<ChannelId>), String> {
    if !queue_trusted(state, persistence) {
        return Ok((Vec::new(), None));
    }
    let (provider, token_hash) = (&persistence.provider, &persistence.token_hash);
    let rooted = pending_queue_file_path(provider, token_hash, channel_id).is_some();
    load_channel_pending_queue_checked(provider, token_hash, channel_id)
        .map_err(|error| if rooted { queue_unread(error) } else { error })
}

/// `absorb_disk_queue` for arms that only need its read error to stop before their write.
pub(super) fn absorb_disk_queue_error(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    persistence: &QueuePersistenceContext,
) -> Option<String> {
    absorb_disk_queue(state, channel_id, persistence).persistence_error
}

pub(super) fn restart_drain_legacy(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    persistence: &QueuePersistenceContext,
) -> RestartDrainResult {
    state.last_persistence = Some(persistence.clone());
    let read_only_v2 = pending_queue_file_path(
        &persistence.provider,
        &persistence.token_hash,
        channel_id,
    )
    .and_then(|path| std::fs::read_to_string(path).ok())
    .is_some_and(|content| {
        matches!(
            super::queued_head::compat::inspect(&content),
            Ok(super::queued_head::compat::SnapshotRead::ReadOnlyV2(v2))
                if !super::queued_head::compat::ownerless_v2_writable(&persistence.provider, &v2)
        )
    });
    // Only a parsed V2 snapshot skips legacy writes; read/parse failures still take the checked
    // legacy path. Any legacy backlog must remain a restart failure rather than be lost on exit.
    let persistence_error = if read_only_v2 {
        (!state.intervention_queue.is_empty()).then(|| {
            format!(
                "read-only V2 queue for channel {channel_id} still has {} legacy queued item(s)",
                state.intervention_queue.len()
            )
        })
    } else {
        absorb_disk_queue_error(state, channel_id, persistence)
            .or_else(|| persist_queue(state, channel_id, persistence).err())
    };
    RestartDrainResult {
        queued_count: if read_only_v2 || persistence_error.is_some() {
            0
        } else {
            state.intervention_queue.len()
        },
        persistence_error,
    }
}

impl RequeueInterventionResult {
    /// The requeue was refused because the disk queue could not be read first.
    pub(super) fn absorb_failed(error: String) -> Self {
        Self {
            enqueued: false,
            refusal_reason: None,
            queue_exit_events: Vec::new(),
            persistence_error: Some(error),
        }
    }
}

pub(super) fn hydrate_pending_queue_from_disk_if_present(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    persistence: &QueuePersistenceContext,
) -> HydratePendingQueueResult {
    let loaded = super::queued_head::adopt(state, channel_id, persistence)
        .and_then(|()| load_trusted_queue(state, channel_id, persistence));
    let (disk_items, mut restored_override) = match loaded {
        Ok(loaded) => loaded,
        Err(error) => {
            return HydratePendingQueueResult {
                queue_len_after: state.intervention_queue.len(),
                persistence_error: Some(error),
                ..Default::default()
            };
        }
    };

    let mut effective_persistence = persistence.clone();
    if effective_persistence.dispatch_role_override.is_none() {
        effective_persistence.dispatch_role_override =
            restored_override.map(|channel| channel.get());
    }
    let mut result = if disk_items.is_empty() {
        HydratePendingQueueResult {
            absorbed: 0,
            queue_len_after: state.intervention_queue.len(),
            restored_override,
            persistence_error: None,
        }
    } else {
        hydrate_pending_queue_into_state(
            state,
            channel_id,
            disk_items,
            effective_persistence.clone(),
            restored_override,
        )
    };
    if result.persistence_error.is_some() || state.pending_user_dispatch.is_some() {
        return result;
    }
    restored_override = result.restored_override;
    let marker = marker_trusted(state, persistence).then(|| {
        load_channel_pending_dispatch_marker(
            &persistence.provider,
            &persistence.token_hash,
            channel_id,
        )
    });
    let Some((marker, marker_override)) = marker.flatten() else {
        return result;
    };
    if restored_override.is_none() {
        restored_override = marker_override;
    }
    if effective_persistence.dispatch_role_override.is_none() {
        effective_persistence.dispatch_role_override =
            restored_override.map(|channel| channel.get());
    }
    let marker_result = merge_pending_dispatch_marker_into_state(
        state,
        channel_id,
        marker,
        effective_persistence,
        restored_override,
        "hydrate_pending_dispatch_marker",
        true,
    );
    result.absorbed += marker_result.absorbed;
    result.queue_len_after = marker_result.queue_len_after;
    result.restored_override = marker_result.restored_override;
    result.persistence_error = marker_result.persistence_error;
    result
}

pub(super) fn reconcile_pending_dispatch_marker_before_take_next(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    persistence: &QueuePersistenceContext,
) -> Option<TakeNextSoftResult> {
    let absorb_error = (state.pending_user_dispatch.is_none())
        .then(|| absorb_disk_queue(state, channel_id, persistence).persistence_error)
        .flatten();
    if state.pending_user_dispatch.is_some() || absorb_error.is_some() {
        return Some(TakeNextSoftResult {
            selection_stale: false,
            intervention: None,
            dispatch_lease: None,
            has_more: state
                .intervention_queue
                .iter()
                .any(|item| item.mode == InterventionMode::Soft),
            queue_len_after: state.intervention_queue.len(),
            queue_exit_events: Vec::new(),
            persistence_error: absorb_error,
        });
    }

    let marker = marker_trusted(state, persistence).then(|| {
        load_channel_pending_dispatch_marker(
            &persistence.provider,
            &persistence.token_hash,
            channel_id,
        )
    });
    let Some((mut marker, marker_override)) = marker.flatten() else {
        return None;
    };
    if super::clear_fence::refuses(state, &marker) {
        return None;
    }
    let marker_id = marker.message_id;
    let marker_ids = intervention_dedup_ids(&marker);
    let stale_duplicate = marker_ids.iter().all(|id| {
        queued_intervention_contains_message_id(&state.intervention_queue, *id)
            || state.active_user_message_id == Some(*id)
    });
    if stale_duplicate {
        delete_pending_dispatch_marker_with_persistence(
            persistence,
            channel_id,
            "take_next_soft_stale_marker",
        );
        clear_recently_valve_cleared_dispatch_if_matches(state, marker_id);
        return None;
    }
    if marker_recently_valve_cleared(state, marker_id) {
        return None;
    }
    let mut stripped_existing_source = false;
    for present_id in marker_ids.iter().copied().filter(|id| {
        queued_intervention_contains_message_id(&state.intervention_queue, *id)
            || state.active_user_message_id == Some(*id)
    }) {
        strip_source_message_id_from_intervention(&mut marker, present_id);
        stripped_existing_source = true;
    }
    if stripped_existing_source
        && (marker.source_message_ids.is_empty()
            || (marker.text.trim().is_empty() && marker.pending_uploads.is_empty()))
    {
        delete_pending_dispatch_marker_with_persistence(
            persistence,
            channel_id,
            "take_next_soft_stale_marker",
        );
        clear_recently_valve_cleared_dispatch_if_matches(state, marker_id);
        return None;
    }

    let mut effective_persistence = persistence.clone();
    if effective_persistence.dispatch_role_override.is_none() {
        effective_persistence.dispatch_role_override = marker_override.map(|channel| channel.get());
    }
    let marker_result = merge_pending_dispatch_marker_into_state(
        state,
        channel_id,
        marker,
        effective_persistence,
        marker_override,
        "take_next_soft_restore_marker",
        true,
    );
    if let Some(error) = marker_result.persistence_error {
        return Some(TakeNextSoftResult {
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
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Instant;

    use super::super::pending_queue_persistence::{
        load_channel_pending_queue, save_channel_pending_dispatch_marker,
    };
    use super::super::test_support::{AGENTDESK_ROOT_DIR_ENV, lock_test_env};
    use super::super::{
        ChannelMailboxRegistry, ChannelMailboxState, Intervention, InterventionMode,
        QueuePersistenceContext,
    };
    use super::*;
    use crate::services::provider::ProviderKind;
    use poise::serenity_prelude::{ChannelId, MessageId, UserId};

    struct EnvGuard {
        previous: Option<String>,
    }

    impl EnvGuard {
        fn set_root(root: &Path) -> Self {
            let previous = std::env::var(AGENTDESK_ROOT_DIR_ENV).ok();
            unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, root) };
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

    fn make_intervention(
        message_id: MessageId,
        source_ids: &[MessageId],
        text: &str,
    ) -> Intervention {
        Intervention {
            author_id: UserId::new(100),
            author_is_bot: false,
            message_id,
            queued_generation: crate::services::discord::runtime_store::process_generation(),
            source_message_ids: source_ids.to_vec(),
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

    fn single_source_intervention(message_id: MessageId, text: &str) -> Intervention {
        make_intervention(message_id, &[message_id], text)
    }

    fn run_async<F: std::future::Future>(fut: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(fut)
    }

    #[test]
    fn hydrate_preserves_captionless_image_after_legacy_head_source_strip() {
        let _lock = lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = EnvGuard::set_root(tmp.path());

        let provider = ProviderKind::Claude;
        let token_hash = "hydrate-captionless-image-after-legacy-head-strip";
        let persistence = QueuePersistenceContext::new(&provider, token_hash, None);
        let channel_id = ChannelId::new(4_132_304);
        let text_id = MessageId::new(4_132_305);
        let image_id = MessageId::new(4_132_306);
        let image_upload = "attachment://captionless-image.png".to_string();
        let mut state = ChannelMailboxState::default();
        state
            .intervention_queue
            .push(single_source_intervention(text_id, "already queued text"));
        let mut legacy_merged =
            make_intervention(image_id, &[text_id, image_id], "already queued text\n");
        legacy_merged.pending_uploads = vec![image_upload.clone().into()];

        let result = hydrate_pending_queue_into_state(
            &mut state,
            channel_id,
            vec![legacy_merged],
            persistence,
            None,
        );

        assert_eq!(result.absorbed, 1);
        assert_eq!(result.queue_len_after, 2);
        assert!(result.persistence_error.is_none());
        let image = state
            .intervention_queue
            .iter()
            .find(|item| item.message_id == image_id)
            .expect("captionless image source must survive hydrate stripping");
        assert_eq!(image.source_message_ids, vec![image_id]);
        assert!(image.text.trim().is_empty());
        assert_eq!(image.pending_uploads, vec![image_upload]);
    }

    mod hydrate_corrupt_queue_tests;
    mod restart_drain_tests;
    mod restored_merge_tests;
}
