//! The mailbox `Clear` arm: release the active turn, drain the queue, its head and
//! reservation, and report every discarded inbound id.

use std::{
    path::Path,
    sync::Arc,
    time::{Instant, SystemTime},
};

use poise::serenity_prelude::{ChannelId, MessageId};

use super::closed_verdict::MailboxRefusal;
use super::pending_queue_persistence::{
    load_channel_pending_dispatch_marker_checked, pending_queue_item_to_intervention,
    remove_channel_pending_dispatch_marker,
};
use super::{
    ChannelMailboxState, ClearChannelResult, PendingQueueItem, QueueExitEvent, QueueExitKind,
    QueuePersistenceContext, clear_pending_user_dispatch, queued_head, release_active_turn_anchor,
};
use crate::services::discord::runtime_store::{self, AtomicWriteContext, critical_publish};
use queued_head::{
    SnapshotMeta,
    compat::SnapshotRead,
    v2::{Owner, file},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ActivePolicy {
    Release,
    Preserve,
}

type ClearMemory = Arc<dyn Fn(Option<u64>) + Send + Sync>;

#[derive(Clone, Default)]
pub(super) struct ClearPurpose(Option<ClearMemory>);

impl ClearPurpose {
    pub(super) fn explicit(finish: ClearMemory) -> Self {
        Self(Some(finish))
    }

    pub(super) fn checkpoint(&self, discarded: &[MessageId]) -> Option<u64> {
        self.0.as_ref()?;
        discarded
            .iter()
            .map(|id| id.get())
            .filter(|&id| {
                crate::services::tui_input::input_key::is_real_discord_message_id_value(id)
            })
            .max()
    }

    pub(super) fn finish_memory(&self, checkpoint: Option<u64>) {
        if let Some(finish) = &self.0 {
            finish(checkpoint);
        }
    }
}

pub(super) fn dispatch(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    persistence: QueuePersistenceContext,
    active: ActivePolicy,
    purpose: ClearPurpose,
    reply: super::closed_verdict::VerdictReply<ClearChannelResult>,
) {
    let _ = reply.send(clear_and_signal_with_purpose(
        state,
        channel_id,
        persistence,
        active,
        purpose,
    ));
}

/// Clears the state and frees turn-finished waiters when the active turn is released.
fn clear_and_signal(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    persistence: QueuePersistenceContext,
    active: ActivePolicy,
) -> ClearChannelResult {
    clear_and_signal_with_purpose(
        state,
        channel_id,
        persistence,
        active,
        ClearPurpose::default(),
    )
}

fn clear_and_signal_with_purpose(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    persistence: QueuePersistenceContext,
    active: ActivePolicy,
    purpose: ClearPurpose,
) -> ClearChannelResult {
    let result = clear_channel_state(state, channel_id, persistence, active, purpose);
    if result.removed_token.is_some() {
        super::mark_turn_finished_signal_done(channel_id);
    }
    result
}

impl super::ChannelMailboxRegistry {
    /// Clears through the registered actor. With none, runs a new actor's clear on a scratch state
    /// while the vacant entry blocks a racing spawn, so the files are cleared and no mailbox is minted.
    pub async fn clear_without_spawn(
        &self,
        channel_id: ChannelId,
        persistence: QueuePersistenceContext,
    ) -> Result<(ClearChannelResult, Option<super::ChannelMailboxHandle>), MailboxRefusal> {
        let handle = match self.handles.entry(channel_id) {
            dashmap::mapref::entry::Entry::Occupied(entry) => entry.get().clone(),
            dashmap::mapref::entry::Entry::Vacant(_spawn_blocked) => {
                let mut state = ChannelMailboxState::spawned(
                    channel_id,
                    self.fence_cell(channel_id),
                    self.clear_slot(channel_id),
                );
                let result =
                    clear_and_signal(&mut state, channel_id, persistence, ActivePolicy::Release);
                return Ok((result, None));
            }
        };
        let result = handle.clear_or_refused(persistence).await?;
        Ok((result, Some(handle)))
    }
}

/// What a clear could not write: each write runs again once after a failure.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClearPersistence {
    /// Writes whose retry landed.
    pub retried: Vec<&'static str>,
    /// Writes that failed twice; a restart may restore what they would have removed.
    pub failed: Vec<&'static str>,
    /// Durable input could not be counted, or the mailbox did not answer.
    pub count_unknown: bool,
    /// The running turn's ids with its absorbed sources and a starting turn's: never waiting.
    pub not_waiting: Vec<MessageId>,
}

impl ClearPersistence {
    /// Runs `write`, and once more if it fails; every failure is logged under `what`.
    pub(super) fn attempt(
        &mut self,
        what: &'static str,
        mut write: impl FnMut() -> Result<(), String>,
    ) -> bool {
        let Err(first) = write() else {
            return true;
        };
        tracing::warn!(what, error = %first, "clear write failed; retrying once");
        match write() {
            Ok(()) => self.retried.push(what),
            Err(error) => self.fail(what, &error),
        }
        self.retried.last() == Some(&what)
    }

    fn fail(&mut self, what: &'static str, error: &str) {
        tracing::error!(what, %error, "clear write failed twice; a restart may restore discarded state");
        self.failed.push(what);
    }
}

fn failed(stage: &'static str, error: &str) -> ClearChannelResult {
    tracing::warn!(stage, %error, "clear did not complete");
    ClearChannelResult {
        persistence: ClearPersistence {
            failed: vec![stage],
            count_unknown: true,
            ..Default::default()
        },
        ..Default::default()
    }
}

pub(super) fn clear_channel_state(
    state: &mut ChannelMailboxState,
    channel: ChannelId,
    persistence: QueuePersistenceContext,
    active: ActivePolicy,
    purpose: ClearPurpose,
) -> ClearChannelResult {
    if let Err((stage, error)) = queued_head::finish_clear_before(state, channel) {
        return failed(stage, &error);
    }
    let (path, namespace) = match queued_head::v2_queue(&persistence, channel) {
        Ok(address) => address,
        Err(error) => return failed("queue_read_only", &error),
    };
    let admitted = |state: &mut ChannelMailboxState| {
        active != ActivePolicy::Release
            || super::policy_close::admit_control(state, channel, false).is_ok()
    };
    if let Some(owner) = &state.queued_head.v2 {
        if owner.path != path || owner.snapshot.namespace.as_deref() != Some(namespace.as_str()) {
            return failed(
                "queue_read_only",
                "a different queue namespace holds the channel",
            );
        }
        if !admitted(state) {
            return failed("native_input", "native control refused");
        }
        return clear_installed(state, channel, &persistence, active, purpose);
    }
    let verdict = (|| {
        let file = file::lock(&path, true)?;
        let observed = file.read()?;
        let format = observed
            .bytes()
            .map(queued_head::compat::inspect)
            .transpose()?;
        match format {
            Some(SnapshotRead::ReadOnlyV2(snapshot)) => {
                snapshot.verify_namespace(&namespace)?;
                if !runtime_store::durable_publish::directory_flush_supported(file.path()) {
                    return Err("V2 queue durability unsupported on this platform".into());
                }
                if !admitted(state) {
                    return Ok(failed("native_input", "native control refused"));
                }
                match Owner::adopt_observed(&file, observed, namespace) {
                    Ok(owner) => state.queued_head.v2 = Some(owner),
                    Err(error) => {
                        return Ok(release_v2(
                            state,
                            channel,
                            &persistence,
                            active,
                            failed("queue_publish", &error),
                        ));
                    }
                }
                drop(file);
                Ok(clear_installed(
                    state,
                    channel,
                    &persistence,
                    active,
                    purpose,
                ))
            }
            legacy => {
                if observed.bytes().is_none() && crate::domain::file_sync::PARENT_DIR_FSYNC_FLUSHES
                {
                    file.confirm(&observed)?;
                } else {
                    file.current(&observed)?;
                }
                if !admitted(state) {
                    return Ok(failed("native_input", "native control refused"));
                }
                let (items, meta) = match legacy {
                    Some(SnapshotRead::Legacy(items, meta)) => (items, meta),
                    _ => (Vec::new(), None),
                };
                let result = clear_legacy(
                    state,
                    channel,
                    &persistence,
                    active,
                    file.path(),
                    items,
                    meta.as_deref(),
                );
                drop(file);
                if result.persistence.failed.is_empty() {
                    let checkpoint = purpose.checkpoint(&result.discarded_message_ids);
                    if let Some(goal) = checkpoint {
                        runtime_store::save_last_message_id(
                            persistence.provider.as_str(),
                            channel.get(),
                            goal,
                        );
                        runtime_store::catch_up_progress::advance(
                            &persistence.provider,
                            channel,
                            goal,
                            runtime_store::catch_up_progress::Origin::ExplicitDiscard,
                        );
                    }
                    purpose.finish_memory(checkpoint);
                }
                Ok(result)
            }
        }
    })();
    verdict.unwrap_or_else(|error: String| failed("queue_read_only", &error))
}

fn clear_installed(
    state: &mut ChannelMailboxState,
    channel: ChannelId,
    persistence: &QueuePersistenceContext,
    active: ActivePolicy,
    purpose: ClearPurpose,
) -> ClearChannelResult {
    state.last_persistence = Some(persistence.clone());
    let cleared = (|| {
        queued_head::finish_clear_before(state, channel)?;
        if let Some(owner) = state.queued_head.v2.as_mut()
            && let Err(error) = owner.recover()
            && owner.pending.is_some()
        {
            return Err(("queue_publish", error));
        }
        let (stage, error) =
            match queued_head::start_v2_clear(state, channel, persistence, active, purpose.clone())
            {
                Ok(result) => return Ok(result),
                Err(failure) => failure,
            };
        if stage != "queue_publish" {
            return Err((stage, error));
        }
        match error.as_str() {
            "snapshot changed outside owner" => {
                let (path, namespace) = queued_head::v2_queue(persistence, channel)
                    .map_err(|error| ("queue_publish", error))?;
                let file = file::lock(&path, false).map_err(|error| ("queue_publish", error))?;
                let observed = file.read().map_err(|error| ("queue_publish", error))?;
                if observed.bytes().is_none() {
                    return Err(("queue_publish", "stale V2 queue disappeared".into()));
                }
                let owner = Owner::adopt_observed(&file, observed, namespace)
                    .map_err(|error| ("queue_publish", error))?;
                state.queued_head.v2 = Some(owner);
            }
            "old snapshot confirmed; transition not committed" => {}
            _ => return Err((stage, error)),
        }
        queued_head::finish_clear_before(state, channel)?;
        let mut result = queued_head::start_v2_clear(state, channel, persistence, active, purpose)?;
        if !result.persistence.failed.contains(&"queue_publish")
            && !result.persistence.retried.contains(&"queue_publish")
        {
            result.persistence.retried.push("queue_publish");
        }
        Ok(result)
    })()
    .unwrap_or_else(|(stage, error)| failed(stage, &error));
    release_v2(state, channel, persistence, active, cleared)
}

fn release_v2(
    state: &mut ChannelMailboxState,
    channel: ChannelId,
    persistence: &QueuePersistenceContext,
    active: ActivePolicy,
    mut result: ClearChannelResult,
) -> ClearChannelResult {
    if active == ActivePolicy::Release {
        result.removed_token =
            release_active_turn_anchor(state, channel, Some(&persistence.provider));
    }
    result
}

fn clear_legacy(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    persistence: &QueuePersistenceContext,
    active: ActivePolicy,
    path: &Path,
    items: Vec<PendingQueueItem>,
    meta: Option<&SnapshotMeta>,
) -> ClearChannelResult {
    state.last_persistence = Some(persistence.clone());
    let namespace = super::remint_fence::namespace(persistence);
    let disk_trusted = state.remint_fence.trusts_queue(&namespace);
    let read = (state.remint_fence.trusts_marker(&namespace))
        .then(|| dequeued_input(state, channel_id, &persistence))
        .transpose();
    let marker_unreadable = read.is_err();
    let marker = read.ok().flatten().flatten();
    let disk: Vec<_> = if active == ActivePolicy::Preserve && disk_trusted {
        let now = SystemTime::now();
        let instant = Instant::now();
        items
            .into_iter()
            .map(|item| pending_queue_item_to_intervention(item, now, instant))
            .collect()
    } else {
        Vec::new()
    };
    // Read before the release, which forgets the running turn's absorbed sources.
    let protected = running_turn_ids(
        state.active_user_message_id,
        &state.active_absorbed_source_ids,
    );
    let mut not_waiting = protected.clone();
    let mut discarded_message_ids = Vec::new();
    let removed_token = if active == ActivePolicy::Release {
        not_waiting.extend(state.pending_user_dispatch);
        not_waiting.extend(state.pending_user_dispatch_source_ids.iter().copied());
        discarded_message_ids.extend(state.active_user_message_id);
        release_active_turn_anchor(state, channel_id, Some(&persistence.provider))
    } else {
        None
    };
    // Liveness-blind: an orphaned reservation is discarded all the same.
    discarded_message_ids.extend(reserved_ids(
        state.pending_user_dispatch,
        &state.pending_user_dispatch_source_ids,
    ));
    let mut waiting: Vec<_> = marker
        .into_iter()
        .chain(state.intervention_queue.drain(..))
        .chain(disk)
        .collect();
    if active == ActivePolicy::Preserve {
        let seen = std::cell::RefCell::new(
            protected
                .iter()
                .copied()
                .collect::<std::collections::BTreeSet<_>>(),
        );
        super::active_source_dedup::purge_sources_from_queue(&mut waiting, |_, id| {
            !seen.borrow_mut().insert(id)
        });
    }
    let queue_exit_events: Vec<QueueExitEvent> = waiting
        .into_iter()
        .map(|intervention| QueueExitEvent::new(intervention, QueueExitKind::Superseded))
        .collect();
    for event in &queue_exit_events {
        let item = &event.intervention;
        discarded_message_ids.push(item.message_id);
        discarded_message_ids.extend(item.source_message_ids.iter().copied());
    }
    let (injected, unknown_reservation) = if active == ActivePolicy::Preserve {
        super::injected_inputs::discard_waiting_reservation(state, &protected)
    } else {
        (None, false)
    };
    discarded_message_ids.extend(injected);
    let waiting: Vec<_> = discarded_message_ids
        .iter()
        .copied()
        .filter(|id| !protected.contains(id))
        .collect();
    if active == ActivePolicy::Preserve {
        state.remint_fence.note_discarded(&waiting);
    }
    if active == ActivePolicy::Preserve {
        discarded_message_ids = waiting;
    }
    clear_pending_user_dispatch(state);
    state.recently_valve_cleared_dispatch = None;
    // An explicit clear discards the queued head too, whatever its phase.
    queued_head::release_for_clear(state, persistence);
    state.remint_fence.begin_clear();
    if disk_trusted && let Some(meta) = meta {
        queued_head::keep_disk_terminal(state, meta);
    }
    let mut persistence = write_cleared_files(state, channel_id, persistence, path);
    persistence.not_waiting = not_waiting;
    persistence.count_unknown = marker_unreadable || unknown_reservation;
    let removed_inputs = queue_exit_events
        .iter()
        .map(|event| event.intervention.clone())
        .collect();
    ClearChannelResult {
        queue_drained: true,
        removed_token,
        queue_exit_events,
        discarded_message_ids,
        persistence,
        removed_inputs,
    }
}

/// The IDs a running turn holds, which a `Preserve` clear keeps.
pub(super) fn running_turn_ids(
    active: Option<MessageId>,
    absorbed: &[MessageId],
) -> Vec<MessageId> {
    active.into_iter().chain(absorbed.iter().copied()).collect()
}

/// The IDs a dequeued but unclaimed input reserves for dispatch, which every clear discards.
fn reserved_ids(
    pending: Option<MessageId>,
    sources: &[MessageId],
) -> impl Iterator<Item = MessageId> + '_ {
    pending.into_iter().chain(sources.iter().copied())
}

impl super::ChannelMailboxSnapshot {
    /// Whether a `Preserve` clear of this mailbox discards anything from memory: a queued input, a
    /// dispatch reservation with an ID the running turn does not hold, or the injection reservation.
    pub fn preserve_clear_takes_anything(&self) -> bool {
        let protected = running_turn_ids(
            self.active_user_message_id,
            &self.active_absorbed_source_ids,
        );
        let queued = (self.intervention_queue.iter()).flat_map(|item| {
            std::iter::once(item.message_id).chain(item.source_message_ids.iter().copied())
        });
        let reserved = reserved_ids(
            self.pending_user_dispatch,
            &self.pending_user_dispatch_source_ids,
        );
        queued.chain(reserved).any(|id| !protected.contains(&id))
            || self.clear_takes_injection_reservation
    }
}

/// The input a dispatch marker still holds beyond what the queue or the active turn holds, so the
/// clear reports it discarded like the queue; an unreadable marker is an error.
fn dequeued_input(
    state: &ChannelMailboxState,
    channel_id: ChannelId,
    persistence: &QueuePersistenceContext,
) -> Result<Option<super::Intervention>, String> {
    let (provider, token_hash) = (&persistence.provider, persistence.token_hash.as_str());
    let marker = load_channel_pending_dispatch_marker_checked(provider, token_hash, channel_id)
        .inspect_err(|error| tracing::warn!(%error, "clear could not read the dispatch marker"))?;
    let Some((mut marker, _)) = marker else {
        return Ok(None);
    };
    let held = |id: &MessageId| {
        state.active_user_message_id == Some(*id)
            || state
                .intervention_queue
                .iter()
                .any(|item| item.message_id == *id || item.source_message_ids.contains(id))
    };
    let mut ids = marker.source_message_ids.clone();
    if !ids.contains(&marker.message_id) {
        ids.push(marker.message_id);
    }
    let held: Vec<MessageId> = ids.iter().copied().filter(held).collect();
    if held.len() == ids.len() {
        return Ok(None);
    }
    for id in held {
        super::active_source_dedup::strip_source_message_id_from_intervention(&mut marker, id);
    }
    Ok(Some(marker))
}

/// Removes the queue file and dispatch marker and publishes the empty snapshot, each on its own, so
/// a restart reads as little old state as possible; only rewritten namespaces are trusted again.
fn write_cleared_files(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    persistence: &QueuePersistenceContext,
    path: &Path,
) -> ClearPersistence {
    let mut report = ClearPersistence::default();
    let (provider, token_hash) = (&persistence.provider, persistence.token_hash.as_str());
    let unlinked = report.attempt("queue_unlink", || {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(after) = take_fault(channel_id, Op::Queue) {
            if after {
                let _ = std::fs::remove_file(path);
            }
            return Err(format!("injected removal failure {}", path.display()));
        }
        unlink(path)
    });
    let marker_removed = report.attempt("marker_unlink", || {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(after) = take_fault(channel_id, Op::Marker) {
            if after {
                remove_channel_pending_dispatch_marker(provider, token_hash, channel_id)?;
            }
            return Err("injected dispatch marker removal failure".to_string());
        }
        remove_channel_pending_dispatch_marker(provider, token_hash, channel_id)
    });
    let meta = Some(&state.queued_head.meta).filter(|meta| meta.is_set());
    let snapshot =
        queued_head::snapshot_json(Vec::new(), meta).unwrap_or_else(|_| "[]".to_string());
    let published = report.attempt("queue_publish", || {
        #[cfg(any(test, feature = "test-support"))]
        if super::pending_queue_persistence::save_fault::take(channel_id) {
            return Err(format!(
                "injected pending queue save failure {}",
                path.display()
            ));
        }
        let context = AtomicWriteContext::new("discord_pending_queue")
            .provider(provider.as_str())
            .token_hash(token_hash)
            .channel_id(channel_id.get());
        critical_publish(path, &snapshot, context)
    });
    let namespace = super::remint_fence::namespace(persistence);
    if published {
        queued_head::record_write(state);
    } else if unlinked {
        state.remint_fence.trust_queue(&namespace);
    }
    if marker_removed {
        state.remint_fence.trust_marker(&namespace);
    }
    report
}

/// Removes `path`; a missing file is already removed. The parent is synced so the removal survives.
fn unlink(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => crate::domain::file_sync::fsync_parent_dir(path)
            .map_err(|error| format!("sync after removing {}: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("remove {}: {error}", path.display())),
    }
}

/// Which removal a test fault fails.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Queue,
    Marker,
}

#[cfg(any(test, feature = "test-support"))]
static FAULTS: std::sync::Mutex<Vec<(ChannelId, Op, bool)>> = std::sync::Mutex::new(Vec::new());

#[cfg(any(test, feature = "test-support"))]
fn take_fault(channel: ChannelId, op: Op) -> Option<bool> {
    let mut armed = FAULTS.lock().unwrap_or_else(|e| e.into_inner());
    let index = armed
        .iter()
        .position(|(c, o, _)| *c == channel && *o == op)?;
    Some(armed.remove(index).2)
}

#[cfg(any(test, feature = "test-support"))]
impl super::ChannelMailboxRegistry {
    /// Test-only: fail the channel's next `times` clear removals of its queue file, or of its
    /// dispatch marker; `after_removal` removes the file before reporting the failure.
    pub fn fail_clear_removals(
        channel: ChannelId,
        marker: bool,
        times: usize,
        after_removal: bool,
    ) {
        let op = if marker { Op::Marker } else { Op::Queue };
        let mut armed = FAULTS.lock().unwrap_or_else(|e| e.into_inner());
        armed.extend(std::iter::repeat_n((channel, op, after_removal), times));
    }
}

#[cfg(all(test, unix))]
mod merge_tests {
    use super::super::pending_queue_persistence::pending_queue_file_path;
    use super::*;
    use crate::services::provider::{CancelToken, ProviderKind};
    use crate::services::turn_orchestrator::policy_close::ControlCustody;
    use futures::FutureExt;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    struct Admission {
        allowed: AtomicBool,
        calls: AtomicUsize,
    }
    impl ControlCustody for Admission {
        fn input(&self) -> &str {
            "clear-admission"
        }
        fn owns(
            &self,
            _: ChannelId,
            _: Option<&Arc<CancelToken>>,
            _: Option<MessageId>,
            _: Option<&str>,
        ) -> bool {
            true
        }
        fn admit(&self, _: bool) -> Result<(), String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.allowed
                .load(Ordering::SeqCst)
                .then_some(())
                .ok_or("native admission unavailable".into())
        }
    }

    fn context() -> QueuePersistenceContext {
        QueuePersistenceContext::new(&ProviderKind::Claude, "merge-clear", None)
    }

    #[test]
    fn native_8148_merge_clear_admission_precedes_cold_and_adopted_owner() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        for adopted_first in [false, true] {
            let channel = ChannelId::new(8_148_987 + u64::from(adopted_first));
            let (path, namespace) = queued_head::v2_queue(&context(), channel).unwrap();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                &path,
                serde_json::to_vec(&serde_json::json!({
                "version":2,"namespace":namespace,"items":[],"head_injection":null,
                "retained_inputs":[],"terminal_identities":[]}))
                .unwrap(),
            )
            .unwrap();
            let item: super::super::PendingQueueItem = serde_json::from_value(serde_json::json!({
                "author_id":7,"message_id":101,"channel_id":channel.get(),
                "source_message_ids":[101],"queued_generation":1,"text":"waiting"}))
            .unwrap();
            let mut snapshot: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            snapshot["items"] = serde_json::json!([item]);
            std::fs::write(&path, serde_json::to_vec(&snapshot).unwrap()).unwrap();
            let actor = Arc::new(CancelToken::new());
            let mut state = ChannelMailboxState::default();
            state.cancel_token = Some(actor.clone());
            state.active_user_message_id = Some(MessageId::new(100));
            if adopted_first {
                let adopted = clear_channel_state(
                    &mut state,
                    channel,
                    context(),
                    ActivePolicy::Preserve,
                    ClearPurpose::default(),
                );
                assert!(adopted.persistence.failed.is_empty());
                std::fs::write(&path, serde_json::to_vec(&snapshot).unwrap()).unwrap();
            }
            let before = std::fs::read(&path).unwrap();
            let admission = Arc::new(Admission {
                allowed: AtomicBool::new(false),
                calls: AtomicUsize::new(0),
            });
            state.control_custody = Some(admission.clone());
            let signal = super::super::turn_finished_signal(channel);
            signal.reset();

            let refused = clear_and_signal(&mut state, channel, context(), ActivePolicy::Release);
            assert_eq!(refused.persistence.failed, ["native_input"]);
            assert!(refused.removed_token.is_none());
            assert_eq!(admission.calls.load(Ordering::SeqCst), 1);
            assert_eq!(std::fs::read(&path).unwrap(), before);
            assert!(Arc::ptr_eq(state.cancel_token.as_ref().unwrap(), &actor));
            assert!(signal.wait().now_or_never().is_none());

            admission.allowed.store(true, Ordering::SeqCst);
            let cleared = clear_and_signal(&mut state, channel, context(), ActivePolicy::Release);
            assert!(cleared.persistence.failed.is_empty());
            assert!(cleared.removed_token.is_some());
            assert_eq!(admission.calls.load(Ordering::SeqCst), 2);
            assert!(state.cancel_token.is_none());
            assert!(signal.wait().now_or_never().is_some());
            let after: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(after["version"], 2);
            assert_eq!(after["items"], serde_json::json!([]));
            assert_eq!(
                after["admission_binds"],
                serde_json::from_slice::<serde_json::Value>(&before).unwrap()["admission_binds"]
            );
        }
    }

    #[test]
    fn native_8148_merge_clear_read_only_refusal_preserves_signal_and_native_intent() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let channel = ChannelId::new(8_148_989);
        let path =
            pending_queue_file_path(&context().provider, &context().token_hash, channel).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let before = br#"{"version":3,"items":[]}"#;
        std::fs::write(&path, before).unwrap();
        let admission = Arc::new(Admission {
            allowed: AtomicBool::new(true),
            calls: AtomicUsize::new(0),
        });
        let mut state = ChannelMailboxState::default();
        state.cancel_token = Some(Arc::new(CancelToken::new()));
        state.control_custody = Some(admission.clone());
        let signal = super::super::turn_finished_signal(channel);
        signal.reset();
        let refused = clear_and_signal(&mut state, channel, context(), ActivePolicy::Release);
        assert_eq!(refused.persistence.failed, ["queue_read_only"]);
        assert!(refused.removed_token.is_none());
        assert!(state.cancel_token.is_some());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(admission.calls.load(Ordering::SeqCst), 0);
        assert!(signal.wait().now_or_never().is_none());
    }
}
