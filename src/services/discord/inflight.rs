//! Inflight turn state persistence.
//!
//! `response_sent_offset`, `current_msg_id`, and `last_watcher_relayed_offset`
//! participate in the relay state contract documented in
//! `docs/relay-state-contract.md` (#1222 / #1224). Any change that touches
//! relay producers/consumers must keep the invariants there satisfied.

mod destructive_commit;
mod finalizer_identity;
mod herdr_turn_evidence;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod herdr_turn_evidence_test_support;
#[cfg(all(test, unix))]
pub(in crate::services::discord) mod herdr_turn_evidence_tests;
#[cfg(unix)]
pub(in crate::services::discord) use herdr_turn_evidence::current_bound_nonce;
pub use herdr_turn_evidence::{herdr_fresh_idle_signal, herdr_turn_held, install_turn_start_sink};
mod host_locator;
pub(in crate::services::discord) use host_locator::PersistedHostLocator;
mod host_recovery_guard;
pub use host_recovery_guard::{
    KeyedTeardown, clear_channel_session, keyed_is_legacy_tmux, keyed_teardown, teardown_for_lookup,
};
#[cfg(unix)]
pub(in crate::services::discord) use host_recovery_guard::{
    marker_witness, mirror_host_for_lookup,
};
#[cfg(any(test, feature = "test-support"))]
pub use stale_read_test_support::{
    seed_session_row, seed_session_row_hashed, seed_session_row_keyed,
};
#[cfg(any(test, feature = "test-support"))]
pub mod invariant_test_capture;
pub mod model;
mod native_stop_pin;
#[cfg(unix)]
pub use native_stop_pin::BusyNativeInput;
pub use native_stop_pin::{
    bind_native_stop_pin, historical_input_verified, record_native_busy_child,
    restore_native_stop_pin,
};
#[cfg(all(test, unix))]
#[path = "inflight/native_stop_pin/retry_tests.rs"]
mod native_stop_pin_retry_tests;
#[cfg(test)]
#[path = "inflight/native_stop_pin/serde_tests.rs"]
mod native_stop_pin_serde_tests;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use native_stop_pin::native_pin_observation_count;
pub mod read_only_owner_snapshot;
mod runtime_view;
pub use runtime_view::install_codex_absence_reader;
pub(in crate::services::discord) mod terminal_delivery_evidence_loss;
mod terminal_receipt_stamp;
pub use terminal_receipt_stamp::stamp_terminal_receipt_if_matches_identity;
// Re-export the domain model at its existing visibility for root and sibling callers.
pub use model::{
    InflightTurnIdentity, InflightTurnState, RelayOwnerKind, TerminalReceiptStamp, TurnSource,
    opt_channel_id, opt_message_id, optional_message_id, transfer_end,
};

impl InflightTurnState {
    pub fn effective_busy_followup_retry_user_msg_id(&self) -> u64 {
        if self.busy_followup_retry_user_msg_id == 0 {
            self.user_msg_id
        } else {
            self.busy_followup_retry_user_msg_id
        }
    }
}

#[cfg(test)]
mod circuit_evidence_tests;
mod circuit_removal;
mod episode_guard;
mod managed_submission;
mod process_driver_start;
pub mod relay_circuit_evidence;
pub mod synthetic_claim;
pub use process_driver_start::{StartEntry, stamp_process_driver_start};
pub mod row_removed;
mod store;
#[cfg(any(test, feature = "test-support"))]
pub static ROW_PUBLICATIONS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

pub(super) use circuit_removal::InflightDeleteRequest;
use circuit_removal::handoff_before_discard_locked;
// #3479: the FS path layout + advisory-lock guard moved to `store.rs`.
// `inflight_state_path` / `lock_inflight_state_path` are re-exported at the module-tree visibility so
// root call sites and `super::*` references in sibling child modules (e.g.
// `budget`) resolve unchanged; `inflight_provider_dir` stays inflight-private
// (root callers only) and is brought in via a plain import. `InflightStateFileLock`
// is named nowhere outside `store` (it only flows as a return type), so it keeps
// its module-tree visibility there without a parent re-export.
pub use destructive_commit::{
    CommitEvidence, DestructiveCancelCommitOutcome, commit_destructive_cancel_locked,
};
pub use episode_guard::{
    InflightEpisodePin, LockedInflightEpisode, adopt_and_lock_inflight_episode,
    lock_inflight_episode,
};
pub use managed_submission::{
    ManagedSubmission, SubmissionFailure, install_managed_submission_boundary,
};
#[cfg(any(test, feature = "test-support"))]
pub use managed_submission::{SubmissionPhase, fault};
pub(in crate::services::discord) use store::InflightDeliveryRewindReason;
#[cfg(any(test, feature = "test-support"))]
pub use store::boot_observation::Probe as SidecarAttemptProbe;
pub use store::inflight_state_path;
pub use store::lock_inflight_state_path;
pub use store::try_lock_inflight_state_path;

// #3715 / #3835: the rebind-origin dead-watcher helpers, staleness predicates,
// and stale data-row cleanup live in this capped sibling.
pub mod rebind_reap;
// Facade re-exports: keep every reap/staleness symbol still referenced by
// discord-module / inflight-core lib code at its original `pub(super)` visibility
// so `inflight::*` paths stay byte-identical after the #3835 move.
pub use self::rebind_reap::{
    DEAD_WATCHER_PROVEN_DEAD_SECS, INFLIGHT_STALENESS_THRESHOLD_SECS, RebindReapOutcome,
    emit_reap_abandoned_rebind_origin, inflight_state_is_stale,
    ownerless_external_input_inflight_is_stale, parse_started_at_unix, parse_updated_at_unix,
    reap_rebind_origin_resuming, rebind_origin_deadline_secs_env,
    should_reap_abandoned_rebind_origin, sweep_reap_dead_watcher_rebind_origin_resuming,
};
// Parent-internal helper (private in the parent before the move): re-imported so
// inflight-core resolves it unchanged, WITHOUT widening it to the discord module.
#[cfg(test)]
use self::rebind_reap::reap_abandoned_rebind_origin_locked_in_root;
// Symbols only referenced by the in-file `#[cfg(test)]` modules (their lib callers
// moved into `rebind_reap`): re-imported test-only so the test modules resolve
// `super::*` unchanged without emitting unused-import warnings in the lib build.
#[cfg(any(test, feature = "test-support"))]
pub use self::rebind_reap::{
    REBIND_ORIGIN_DEADLINE_SECS_DEFAULT, WatcherLiveness,
    ownerless_external_input_inflight_is_stale_at, proven_dead_from_signals,
    reap_dead_watcher_rebind_origin_locked_in_root, should_reap_dead_watcher_rebind_origin,
};
pub mod removal;
#[cfg(any(test, feature = "test-support"))]
#[path = "inflight/removal/stale_read_test_support.rs"]
pub mod stale_read_test_support;
#[cfg(any(test, feature = "test-support"))]
pub use self::save_store::save_inflight_state_in_root;
#[cfg(unix)]
pub(in crate::services::discord) use removal::native_activation_custody;

pub(super) use self::removal::{log_inflight_remove, log_inflight_remove_for_path};
pub mod watcher_state;
pub(in crate::services::discord) use self::watcher_state::{
    WatcherProgressOutcome, WatcherRelayWatermarkPatch, WatcherStreamProgressPatch,
    WatcherTerminalCommitOutcome, WatcherTerminalCommitPatch,
    commit_watcher_terminal_delivery_locked, persist_watcher_relay_watermark_locked,
    persist_watcher_stream_progress_locked,
};
// Typed status-panel / current-message ownership writes, re-exported for `inflight::*` callers.
mod ownership_ops;
#[cfg(test)]
pub(in crate::services::discord) use self::ownership_ops::clear_status_panel_if_owned_generation;
pub(in crate::services::discord) use self::ownership_ops::{
    StatusPanelClearGuard, clear_current_msg_if_matches, clear_status_panel_if_current,
};
// #3960: producer-liveness TOCTOU reclaim for orphaned `SessionBoundRelay`
// TUI-direct rows (the #3876 residual deferred from PR #3953).
mod orphan_relay_reclaim;
pub use self::orphan_relay_reclaim::{
    OrphanRelayReclaimOutcome, downgrade_orphaned_session_bound_relay_owner_locked,
    mark_session_bound_relay_delivered_locked, session_bound_relay_external_input_orphan_shape,
};

// #3835: the store-side CAS "save" and "clear" clusters moved into two capped
// children so this hot state parent retires from the giant-file registry. Every
// symbol is re-exported at its ORIGINAL visibility below (3-tier: pub(crate) /
// pub(in ...discord) / pub(super)), so external flat `inflight::SYMBOL` paths
// (incl. the #3016 core hot files) stay byte-identical. Public API is not
// widened. The shared persist/validate primitives moved to `store.rs`.
pub mod clear_store;
#[cfg(any(test, feature = "test-support"))]
pub use clear_store::inject_archive_read_error;
#[allow(unused_imports)]
pub(in crate::services::discord) use clear_store::operator_disposition_remove_pinned;
pub mod save_store;

// Shared persist/validate primitives (moved to `store.rs`): re-imported at the
// parent's original inflight-private visibility so sibling children resolve
// `super::persist_under_lock` / `super::load_inflight_state_unlocked` /
// `super::persist_under_lock_preserving_updated_at` and the CAS children resolve
// `validate_inflight_state_for_save` (via `use super::*`) unchanged.
use self::store::{
    load_inflight_state_unlocked, persist_readopted_under_lock, persist_under_lock,
    persist_under_lock_preserving_updated_at, validate_inflight_state_for_save,
    validate_inflight_state_for_save_with_delivery_rewind_reason,
};

// Save cluster re-exports (original visibility mirrored). The save child declares
// these `pub(in crate::services::discord)` (the absolute spelling of the parent's
// original `pub(super)`), so this `pub(super)` re-export does not widen the surface.
#[cfg(any(test, feature = "test-support"))]
pub use self::save_store::save_inflight_state;
pub use self::save_store::{
    CreateNewInflightError, save_inflight_delivery_rewind_if_matches_identity,
    save_inflight_state_create_new, save_inflight_state_create_new_fenced,
    save_inflight_state_if_absent,
};
pub use self::save_store::{
    GuardedSaveOutcome, StreamRelayAuthority, bind_recovery_anchor_for_snapshot,
    bind_recovery_anchor_if_matches_identity, clear_long_running_placeholder_if_matches_identity,
    identity_gate::runtime_stamp::CodexRange, is_synthetic_create_state,
    mark_readopted_from_inflight_if_identity_unchanged,
    patch_bridge_entry_state_if_identity_unchanged,
    patch_bridge_entry_state_tracking_placeholder_clear,
    patch_restart_full_response_if_identity_unchanged, patch_restart_mode_if_matches_identity,
    persist_leak_recovery_response_offset_if_matches_identity_locked,
    persist_recovery_output_path_if_matches_identity_locked,
    recovery_anchor_message_if_matches_identity, recovery_anchor_msg_id_if_matches_identity,
    save_existing_inflight_rebind_adoption_if_matches_episode,
    save_existing_inflight_rebind_adoption_if_matches_identity,
    save_existing_inflight_rebind_adoption_with_offset_rebase_if_matches_episode,
    save_existing_inflight_rebind_adoption_with_offset_rebase_if_matches_identity,
    save_inflight_state_if_identity_matches_allow_output_restamp,
    save_inflight_state_if_identity_unchanged, save_inflight_state_if_matches_identity,
    save_stream_tick_state_if_bridge_authority,
    save_stream_tick_state_preserving_current_message_races,
    stamp_runtime_handoff_if_matches_identity, touch_inflight_state_if_matches_identity,
};
// Clear/Abandon cluster re-exports (original visibility mirrored).
pub use self::clear_store::{
    GuardedClearOutcome, clear_inflight_state, clear_inflight_state_if_matches,
    clear_inflight_state_if_matches_zero_owned,
};
pub use self::clear_store::{
    ReconcileClearOutcome, archive_inflight_state_if_matches_identity_generation,
    clear_inflight_state_for_captured_episode, clear_inflight_state_for_reconcile,
    clear_inflight_state_for_snapshot, clear_inflight_state_if_matches_identity,
    clear_inflight_state_if_matches_identity_after_delivery,
    clear_inflight_state_if_matches_identity_generation,
    clear_inflight_state_if_matches_identity_returning_row,
    clear_inflight_state_if_matches_identity_turn_nonce,
    clear_lifecycle_inflight_state_if_matches_identity_after_death_evidence,
    clear_rebind_origin_for_reconcile, clear_rebind_origin_inflight_state_if_matches_identity,
    refresh_inflight_last_offset_if_matches_identity, row_is_current_generation,
};
#[cfg(unix)]
pub(in crate::services::discord) use self::clear_store::{rename_locked_row, unlink_locked_row};
// `clear_*_in_root` seams reached by inflight-core in production (health recovery
// engine): the clear child declares them `pub(in crate::services::discord)`.
pub use self::clear_store::{
    clear_inflight_state_if_matches_in_root, clear_inflight_state_if_matches_zero_owned_in_root,
};
// `normalize_response_sent_offset` is consumed by the `watcher_state` sibling in
// production, so it stays re-imported here at the parent's original private seam.
use self::clear_store::normalize_response_sent_offset;
#[cfg(any(test, feature = "test-support"))]
pub use self::clear_store::refresh_inflight_last_offset_if_matches_identity_in_root;
pub(in crate::services::discord) use finalizer_identity::parse_inflight_state_content;
use finalizer_identity::{
    backfill_finalizer_turn_id_under_lock, parse_inflight_state_content_with_finalizer_backfill,
    read_inflight_state_content,
};
use std::fs;
use std::path::{Path, PathBuf};

use chrono::TimeZone;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::runtime_store::{discord_inflight_root, sync_removed};
use crate::domain::lifecycle::InflightRestartMode;
use crate::services::agent_protocol::RuntimeHandoffKind;
// #3552: short alias for the invariant-severity hint forwarded to observability.
use crate::services::observability::InvariantSeverity as ObsSeverity;
use crate::services::provider::ProviderKind;

// #2235 (follow-up to #2213): bump v7→v8. v7 added `runtime_kind` without a
// version change, so new→old rollbacks could read rows whose FIFO synthesis
// was elided for ClaudeTui and reject recovery with a misleading "input fifo
// path missing" notice. v8 marks the shape shipping the compat-fixed
// `input_fifo_path` alongside ClaudeTui plus the silent-skip recovery branch;
// old binaries deserialize v8 rows via `#[serde(default)]` (compat window:
// one release each direction).
//
// FIX #6 (Codex P2): bump v8→v9. v9 persists the originating Intervention's
// follow-up requeue context (`followup_reply_context`,
// `followup_has_reply_boundary`, `followup_merge_consecutive`,
// `followup_pending_uploads`) so a follow-up
// that hit a PRE-submit busy-timeout with requeue enabled can rebuild the
// retry Intervention faithfully instead of dropping its attachments / reply
// context. All these fields are `#[serde(default)]`, so v8 rows
// (and rows written by binaries that pre-date this field) still deserialize and
// simply yield empty/None — no recovery regression, full compat each direction.
const INFLIGHT_STATE_VERSION: u32 = 9;
/// #3581: current Unix epoch seconds (wall clock). Used to stamp a
/// rebind-origin row's birth time at creation.
pub(super) fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub use removal::inflight_runtime_root;

/// #2235: expose the local `INFLIGHT_STATE_VERSION` so the recovery engine
/// can decide whether an on-disk row was authored by a newer binary (i.e.
/// `state.version > inflight_state_version()`). Read-only accessor — the
/// constant itself stays private so we control the single bump site.
pub fn inflight_state_version() -> u32 {
    INFLIGHT_STATE_VERSION
}

pub fn delete_inflight_state_file<'a>(
    request: impl Into<InflightDeleteRequest<'a>>,
    channel_id: u64,
) -> bool {
    request.into().delete(channel_id)
}

fn now_string() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

#[cfg(all(test, unix))]
#[path = "inflight/receipt_boundary_tests.rs"]
mod receipt_boundary_tests;

pub(in crate::services::discord) fn raw_before_start_receipt(content: &str) -> bool {
    #[cfg(all(any(test, feature = "test-support"), unix))]
    stale_read_test_support::note_guard_read();
    match serde_json::from_str::<serde_json::Value>(content) {
        Ok(value) => value
            .as_object()
            .is_some_and(|object| object.contains_key("herdr_before_start_stop")),
        Err(_) => malformed_top_level_receipt_key(content),
    }
}
// Detect an actual top-level key even when later bytes cannot be parsed.
fn malformed_top_level_receipt_key(content: &str) -> bool {
    if !content.trim_start().starts_with('{') {
        return false;
    }
    let bytes = content.as_bytes();
    let (mut depth, mut index, mut key) = (0usize, 0usize, false);
    while index < bytes.len() {
        match bytes[index] {
            b'{' | b'[' => {
                depth += 1;
                if depth == 1 {
                    key = bytes[index] == b'{';
                }
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return false;
                }
            }
            b',' if depth == 1 => key = true,
            b':' if depth == 1 => key = false,
            b'"' => {
                let start = index;
                index += 1;
                while index < bytes.len() {
                    if bytes[index] == b'\\' {
                        index += 2;
                        continue;
                    }
                    if bytes[index] == b'"' {
                        break;
                    }
                    index += 1;
                }
                if index >= bytes.len() {
                    return false;
                }
                let next = bytes[index + 1..]
                    .iter()
                    .find(|byte| !byte.is_ascii_whitespace());
                if depth == 1
                    && key
                    && next == Some(&b':')
                    && serde_json::from_str::<String>(&content[start..=index])
                        .ok()
                        .as_deref()
                        == Some("herdr_before_start_stop")
                {
                    return true;
                }
            }
            _ => {}
        }
        index += 1;
    }
    false
}
fn receipt_protected_path(path: &Path) -> bool {
    fs::read(path).is_ok_and(|bytes| raw_before_start_receipt(&String::from_utf8_lossy(&bytes)))
}
pub fn before_start_receipt_present(provider: &ProviderKind, channel: u64) -> bool {
    inflight_runtime_root()
        .is_some_and(|root| receipt_protected_path(&inflight_state_path(&root, provider, channel)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InflightDeleteOutcome {
    Deleted,
    AlreadyAbsent,
    ProtectedReceipt,
    Failed,
}
pub fn delete_inflight_state_file_checked(
    provider: &ProviderKind,
    channel: u64,
) -> InflightDeleteOutcome {
    let result = std::cell::Cell::new(InflightDeleteOutcome::Failed);
    delete_inflight_state_file(
        InflightDeleteRequest {
            provider,
            result: Some(&result),
        },
        channel,
    );
    result.into_inner()
}

fn bump_save_generation_for_write(
    path: &Path,
    state: &mut InflightTurnState,
) -> Result<(), String> {
    let content = match fs::read_to_string(path) {
        Ok(content) => Some(content),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.to_string()),
    };
    let existing = content
        .as_deref()
        .and_then(|content| serde_json::from_str::<InflightTurnState>(content).ok());
    if existing.is_none() && receipt_protected_path(path) {
        return Err("policy receipt row cannot be parsed".into());
    }
    if existing.is_none()
        && content
            .as_deref()
            .is_some_and(|raw| raw.contains("pending_circuit_evidence"))
    {
        return Err("circuit evidence row cannot be parsed".into());
    }
    relay_circuit_evidence::carry_forward(existing.as_ref(), state)?;
    managed_submission::carry_forward(existing.as_ref(), state);
    native_stop_pin::carry_forward(existing.as_ref(), state);
    herdr_turn_evidence::carry_forward(existing.as_ref(), state);
    state.carry_before_start_receipt_from(existing.as_ref())?;
    let existing_generation = existing
        .map(|existing| existing.save_generation)
        .unwrap_or(0);
    state.save_generation = existing_generation
        .saturating_add(1)
        .max(state.save_generation.saturating_add(1))
        .max(1);
    Ok(())
}

fn turn_id_for_state(state: &InflightTurnState) -> Option<String> {
    (state.user_msg_id != 0).then(|| format!("discord:{}:{}", state.channel_id, state.user_msg_id))
}

fn record_inflight_invariant(
    condition: bool,
    state: &InflightTurnState,
    invariant: &'static str,
    code_location: &'static str,
    message: &'static str,
    details: serde_json::Value,
) -> bool {
    record_inflight_invariant_with_severity(
        condition,
        state,
        invariant,
        code_location,
        message,
        details,
        ObsSeverity::Error,
    )
}

/// #3552 (pure, testable): map the call site's mechanical WARN selection to
/// the tracing level used for an offset-monotonic violation. `true` selects
/// WARN; `false` selects ERROR.
///
/// This helper does not infer why WARN was selected. The call site records the
/// branch discriminators on the structured `invariant_violation` event; since
/// #5500 its payload's `severity` also names the selected level.
fn offset_monotonic_invariant_severity(warn_downgrade_selected: bool) -> ObsSeverity {
    if warn_downgrade_selected {
        ObsSeverity::Warn
    } else {
        ObsSeverity::Error
    }
}

/// #3552: severity-aware variant of `record_inflight_invariant`.
fn record_inflight_invariant_with_severity(
    condition: bool,
    state: &InflightTurnState,
    invariant: &'static str,
    code_location: &'static str,
    message: &'static str,
    details: serde_json::Value,
    severity: ObsSeverity,
) -> bool {
    // #4422: the old test scraped formatted tracing text through a scoped
    // subscriber while tracing callsite/subscriber state changed in parallel.
    // Expose the already-selected typed severity to a thread-local TEST-ONLY
    // witness instead; production logging/event behavior remains byte-identical.
    #[cfg(any(test, feature = "test-support"))]
    if !condition {
        invariant_test_capture::record(invariant, severity, message);
    }
    let turn_id = turn_id_for_state(state);
    crate::services::observability::record_invariant_check_with_severity(
        condition,
        crate::services::observability::InvariantViolation {
            provider: Some(state.provider.as_str()),
            channel_id: Some(state.channel_id),
            dispatch_id: state.dispatch_id.as_deref(),
            session_key: state.session_key.as_deref(),
            turn_id: turn_id.as_deref(),
            invariant,
            code_location,
            message,
            details,
        },
        severity,
    )
}

pub fn inflight_state_allows_idle_tmux_repair_state(state: &InflightTurnState) -> bool {
    state.full_response.trim().is_empty()
        && state.response_sent_offset == 0
        && state.last_watcher_relayed_offset.is_none()
        && state.dispatch_id.as_deref().is_none_or(str::is_empty)
        && state.current_tool_line.is_none()
        && state.last_tool_name.is_none()
        && !state.long_running_placeholder_active
}

pub(crate) fn inflight_state_allows_idle_tmux_repair(
    provider: &ProviderKind,
    channel_id: u64,
) -> Option<bool> {
    load_inflight_state(provider, channel_id)
        .map(|state| inflight_state_allows_idle_tmux_repair_state(&state))
}

#[cfg(test)]
#[path = "inflight/save_store/post_loop_identity_guard_tests.rs"]
mod post_loop_identity_guard_tests;

pub fn inflight_state_file_exists(provider: &ProviderKind, channel_id: u64) -> bool {
    let Some(root) = inflight_runtime_root() else {
        return false;
    };
    inflight_state_path(&root, provider, channel_id).exists()
}

/// Load a single inflight state by provider + channel_id (returns None if missing).
pub fn load_inflight_state(provider: &ProviderKind, channel_id: u64) -> Option<InflightTurnState> {
    #[cfg(any(test, feature = "test-support"))]
    o_seed_observation::writable_load(provider, channel_id);
    let root = inflight_runtime_root()?;
    let path = inflight_state_path(&root, provider, channel_id);
    let data = fs::read_to_string(&path).ok()?;
    let (state, backfilled) = parse_inflight_state_content_with_finalizer_backfill(&data).ok()?;
    if backfilled {
        #[cfg(any(test, feature = "test-support"))]
        o_seed_observation::backfill_attempt(provider, channel_id);
        backfill_finalizer_turn_id_under_lock(&root, &path, provider).or(Some(state))
    } else {
        Some(state)
    }
}

pub fn legacy_channel_state_result(
    provider: &ProviderKind,
    channel: u64,
) -> Result<Option<InflightTurnState>, String> {
    if crate::services::tui_o::cutover::owns_output(channel) {
        return Ok(None);
    }
    load_inflight_state_read_only_result(provider, channel)
}

pub fn legacy_channel_state(provider: &ProviderKind, channel: u64) -> Option<InflightTurnState> {
    legacy_channel_state_result(provider, channel)
        .ok()
        .flatten()
}

/// Load a single inflight state without compatibility backfills or cleanup.
///
/// Use this for diagnostic/read-only probes that must not mutate sidecar state.
pub fn load_inflight_state_read_only(
    provider: &ProviderKind,
    channel_id: u64,
) -> Option<InflightTurnState> {
    load_inflight_state_read_only_result(provider, channel_id)
        .ok()
        .flatten()
}

/// Read without backfills, distinguishing genuine absence from failed observation.
pub fn load_inflight_state_read_only_result(
    provider: &ProviderKind,
    channel_id: u64,
) -> Result<Option<InflightTurnState>, String> {
    #[cfg(any(test, feature = "test-support"))]
    o_seed_observation::read_only_load(provider, channel_id);
    let root = inflight_runtime_root().ok_or("inflight root unavailable")?;
    let path = inflight_state_path(&root, provider, channel_id);
    match fs::read_to_string(path) {
        Ok(data) => parse_inflight_state_content(&data)
            .map(Some)
            .map_err(|e| e.to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(any(test, feature = "test-support"))]
#[path = "inflight/o_seed_observation.rs"]
pub mod o_seed_observation;

#[derive(Debug, Clone)]
pub enum InflightSignal {
    Completed { channel_id: u64, turn_id: u64 },
    RecordedPromptEnded(crate::services::tui_o::store::agy_delivery::TurnKey),
}

#[cfg(any(test, feature = "test-support"))]
#[path = "inflight/synthetic_carry_forward_fixture_test_support.rs"]
pub mod synthetic_carry_forward_fixture_tests;

#[cfg(test)]
fn saved_rows(root: &Path, provider: &ProviderKind) -> Vec<InflightTurnState> {
    let entries = match fs::read_dir(store::inflight_provider_dir(root, provider)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => panic!("{error}"),
    };
    entries
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .map(|path| read_inflight_state_content(&path).unwrap())
        .collect()
}

#[cfg(test)]
mod stall_recovery_tests {
    use super::clear_store::clear_rebind_origin_inflight_state_if_matches_identity_in_root;
    use super::clear_store::{
        clear_inflight_state_if_matches_identity_in_root,
        clear_inflight_state_if_matches_tmux_response_in_root,
    };
    use super::ownership_ops::clear_current_msg_if_matches_in_root;
    use super::save_store::identity_gate::save_existing_inflight_rebind_adoption_if_matches_identity_in_root;
    use super::save_store::{
        save_existing_inflight_rebind_adoption_with_offset_rebase_if_matches_identity_in_root,
        save_inflight_state_if_matches_identity_in_root,
    };
    use super::synthetic_carry_forward_fixture_tests::{
        build_synth_3358, monotonic_3358_test_mutex,
    };
    use super::watcher_state::{
        commit_watcher_terminal_delivery_locked_in_root,
        persist_watcher_stream_progress_locked_in_root,
    };
    use super::{
        GuardedClearOutcome, GuardedSaveOutcome, InflightRestartMode, InflightTurnIdentity,
        InflightTurnState, RelayOwnerKind, WatcherProgressOutcome, WatcherStreamProgressPatch,
        WatcherTerminalCommitOutcome, WatcherTerminalCommitPatch,
        clear_inflight_state_if_matches_in_root,
        clear_inflight_state_if_matches_zero_owned_in_root,
        inflight_state_allows_idle_tmux_repair_state, inflight_state_path,
        refresh_inflight_last_offset_if_matches_identity_in_root, save_inflight_state_in_root,
        saved_rows, validate_inflight_state_for_save,
    };
    use super::{
        INFLIGHT_STALENESS_THRESHOLD_SECS, inflight_state_is_stale,
        ownerless_external_input_inflight_is_stale_at,
    };
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::provider::ProviderKind;
    use chrono::TimeZone;
    use std::path::Path;
    use tempfile::TempDir;

    // #4361: the flake-isolation regression tests live in a child file so their
    // LoC does not count against `inflight.rs`'s frozen `parent_test_residue`
    // ceiling (#4267/#4269 — move the tests, never raise the cap). They reach
    // these fixtures (`build_synth_3358`, `monotonic_3358_test_mutex`, the
    // `_in_root` helpers, …) via `use super::*`.
    mod flake_isolation_4361;

    mod flake_isolation_4422;

    /// `inflight_state_is_stale` must flip to true once `updated_at` is
    /// older than the configured threshold and stay false for fresh state.
    #[test]
    fn inflight_state_is_stale_returns_true_after_threshold() {
        let mut state = InflightTurnState::new(
            ProviderKind::Codex,
            42,
            Some("adk-cdx".to_string()),
            7,
            8,
            9,
            "hello".to_string(),
            None,
            Some("AgentDesk-codex-adk-cdx".to_string()),
            None,
            None,
            0,
        );

        // Anchor `now` and derive `updated_at` from it deterministically so
        // the test is independent of wall clock.
        let now_unix = chrono::Utc::now().timestamp();
        let fresh_unix = now_unix - 5;
        let stale_unix = now_unix - (INFLIGHT_STALENESS_THRESHOLD_SECS as i64) - 1;

        let to_local = |unix: i64| {
            chrono::Local
                .timestamp_opt(unix, 0)
                .single()
                .expect("valid local time")
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        };

        state.updated_at = to_local(fresh_unix);
        assert!(
            !inflight_state_is_stale(&state, now_unix, INFLIGHT_STALENESS_THRESHOLD_SECS),
            "fresh state must NOT be reported as stale"
        );

        state.updated_at = to_local(stale_unix);
        assert!(
            inflight_state_is_stale(&state, now_unix, INFLIGHT_STALENESS_THRESHOLD_SECS),
            "state older than threshold must be reported as stale"
        );

        // Unparseable timestamp must default to "not stale" — never infer
        // staleness from missing data.
        state.updated_at = "garbage-not-a-date".to_string();
        assert!(
            !inflight_state_is_stale(&state, now_unix, INFLIGHT_STALENESS_THRESHOLD_SECS),
            "unparseable updated_at must NOT be treated as stale"
        );
    }

    #[test]
    fn idle_tmux_repair_only_allows_empty_unclaimed_inflight() {
        let mut state = InflightTurnState::new(
            ProviderKind::Claude,
            888,
            Some("adk-cc".to_string()),
            1,
            2,
            3,
            "user prompt".to_string(),
            None,
            Some("AgentDesk-claude-adk-cc".to_string()),
            Some("/tmp/out.jsonl".to_string()),
            Some("/tmp/in.fifo".to_string()),
            0,
        );

        assert!(inflight_state_allows_idle_tmux_repair_state(&state));

        state.current_msg_len = "⠋ Processing...".len();
        assert!(inflight_state_allows_idle_tmux_repair_state(&state));

        state.full_response = "partial".to_string();
        assert!(!inflight_state_allows_idle_tmux_repair_state(&state));
        state.full_response.clear();

        state.last_watcher_relayed_offset = Some(10);
        assert!(!inflight_state_allows_idle_tmux_repair_state(&state));
        state.last_watcher_relayed_offset = None;

        state.dispatch_id = Some("dispatch-1".to_string());
        assert!(!inflight_state_allows_idle_tmux_repair_state(&state));
    }

    #[test]
    fn status_message_id_round_trips_for_status_panel_resume() {
        let temp = crate::config::TestRuntimeRootGuard::new();
        let state = status_panel_test_state(
            42,
            8,
            99,
            Some("AgentDesk-claude-adk-claude"),
            Some(123_456),
        );

        save_inflight_state_in_root(temp.path(), &state).expect("save inflight state");

        let loaded = saved_rows(temp.path(), &ProviderKind::Claude);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].status_message_id, Some(123_456));
        assert_eq!(loaded[0].current_msg_id, 99);
    }

    /// FIX #6 (Codex P2): the follow-up requeue context must survive the
    /// on-disk JSON round-trip, and rows written WITHOUT the fields (legacy
    /// v8 / pre-field rows) must deserialize cleanly to empty/None so requeue
    /// behaves exactly as before for them.
    #[test]
    fn followup_requeue_context_round_trips_and_defaults_when_absent() {
        let temp = TempDir::new().unwrap();
        let mut state = InflightTurnState::new(
            ProviderKind::Claude,
            42,
            Some("adk-claude".to_string()),
            7,
            8,
            99,
            "hello".to_string(),
            Some("session-1".to_string()),
            Some("AgentDesk-claude-adk-claude".to_string()),
            Some("/tmp/out.jsonl".to_string()),
            Some("/tmp/in.fifo".to_string()),
            0,
        );
        state.set_followup_requeue_context(
            Some("quoted reply context".to_string()),
            true,
            true,
            vec![
                crate::services::cluster::attachment_transfer::uploads::Upload::from(
                    "upload://a.png",
                ),
                crate::services::cluster::attachment_transfer::uploads::Upload::from(
                    "upload://b.png",
                ),
            ],
            true,
        );

        save_inflight_state_in_root(temp.path(), &state).expect("save inflight state");
        let loaded = saved_rows(temp.path(), &ProviderKind::Claude);
        assert_eq!(loaded.len(), 1);
        assert_eq!(
            loaded[0].followup_reply_context.as_deref(),
            Some("quoted reply context")
        );
        assert!(loaded[0].followup_has_reply_boundary);
        assert!(loaded[0].followup_merge_consecutive);
        assert_eq!(
            loaded[0].followup_pending_uploads,
            vec![
                crate::services::cluster::attachment_transfer::uploads::Upload::from(
                    "upload://a.png"
                ),
                crate::services::cluster::attachment_transfer::uploads::Upload::from(
                    "upload://b.png"
                )
            ]
        );
        assert!(loaded[0].followup_preserve_on_cancel);

        // A JSON row that omits the new fields entirely (legacy v8 / pre-field
        // shape) must still deserialize, defaulting the follow-up context.
        let mut value = serde_json::to_value(&state).unwrap();
        let obj = value.as_object_mut().unwrap();
        obj.remove("followup_reply_context");
        obj.remove("followup_has_reply_boundary");
        obj.remove("followup_merge_consecutive");
        obj.remove("followup_pending_uploads");
        obj.remove("followup_preserve_on_cancel");
        let legacy: InflightTurnState =
            serde_json::from_value(value).expect("legacy row must deserialize");
        assert_eq!(legacy.followup_reply_context, None);
        assert!(!legacy.followup_has_reply_boundary);
        assert!(!legacy.followup_merge_consecutive);
        assert!(legacy.followup_pending_uploads.is_empty());
        assert!(!legacy.followup_preserve_on_cancel);
    }

    // ---- #3558: watcher locked read-modify-write (offset TOCTOU) tests ----

    /// Seeds a watcher-streaming inflight row in `root` and returns it, with
    /// caller-controlled `last_offset` / `response_sent_offset` / `full_response`
    /// so the offset ownership semantics can be exercised.
    fn seed_watcher_stream_state(
        root: &Path,
        channel_id: u64,
        tmux_session_name: &str,
        full_response: &str,
        last_offset: u64,
    ) -> InflightTurnState {
        let mut state = InflightTurnState::new(
            ProviderKind::Claude,
            channel_id,
            Some("adk-claude".to_string()),
            42,
            42,
            43,
            "prompt".to_string(),
            Some("session-3558".to_string()),
            Some(tmux_session_name.to_string()),
            Some("/tmp/agentdesk-3558.jsonl".to_string()),
            None,
            64,
        );
        state.turn_start_offset = Some(64);
        state.full_response = full_response.to_string();
        state.response_sent_offset = full_response.len();
        state.last_offset = last_offset;
        save_inflight_state_in_root(root, &state).expect("seed watcher stream state");
        state
    }

    fn loaded_row(root: &Path, channel_id: u64) -> InflightTurnState {
        saved_rows(root, &ProviderKind::Claude)
            .into_iter()
            .find(|s| s.channel_id == channel_id)
            .expect("inflight row present")
    }

    /// Writes `state` to its on-disk path bypassing `validate_inflight_state_for_save`
    /// so a test can seed a pre-condition that is itself a (legitimate)
    /// fresh-turn reset / concurrently-advanced watermark without tripping the
    /// `#[cfg(debug_assertions)]` monotonic tripwire — these are exactly the
    /// disk states the helper under test must handle, not produce.
    fn force_write_state(root: &Path, state: &InflightTurnState) {
        let provider = state.provider_kind().expect("known provider");
        let path = inflight_state_path(root, &provider, state.channel_id);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create provider dir");
        }
        let json = serde_json::to_string_pretty(state).expect("serialize state");
        super::super::runtime_store::atomic_write(&path, &json).expect("force write state");
    }

    // ---- #3859: failure-path abandon-request (durable handoff, row deleted) ----

    fn spinner_row(channel_id: u64, user_msg_id: u64, current_msg_id: u64) -> InflightTurnState {
        InflightTurnState::new(
            ProviderKind::Claude,
            channel_id,
            Some("adk-claude".to_string()),
            7,
            user_msg_id,
            current_msg_id,
            "prompt".to_string(),
            Some("session-3859".to_string()),
            Some("AgentDesk-claude-adk-claude".to_string()),
            Some("/tmp/out.jsonl".to_string()),
            None,
            0,
        )
    }

    /// #3558 core: a streaming progress write must PRESERVE the on-disk
    /// `last_offset` (which a concurrent owner-gated refresh advanced) instead
    /// of clobbering it backward from a stale unlocked snapshot.
    #[test]
    fn watcher_stream_progress_preserves_concurrently_advanced_last_offset() {
        let temp = TempDir::new().unwrap();
        let channel_id = 35_580_001;
        let session = "AgentDesk-claude-3558-a";
        let state = seed_watcher_stream_state(temp.path(), channel_id, session, "hello", 100);
        let identity = InflightTurnIdentity::from_state(&state);

        // Concurrent owner-gated refresh advances the persisted watermark to 200
        // (simulating the race window between the old unlocked load and save).
        assert!(refresh_inflight_last_offset_if_matches_identity_in_root(
            temp.path(),
            &ProviderKind::Claude,
            channel_id,
            &identity,
            Some(64),
            "/tmp/agentdesk-3558.jsonl",
            None,
            200,
            RelayOwnerKind::None,
        ));

        // The streaming caller (holding a stale last_offset == 100 implicitly)
        // patches only watcher-owned fields.
        let outcome = persist_watcher_stream_progress_locked_in_root(
            temp.path(),
            &ProviderKind::Claude,
            channel_id,
            Some(&identity),
            session,
            WatcherStreamProgressPatch {
                current_msg_id: Some(43),
                full_response: "hello world".to_string(),
                response_sent_offset: 11,
                current_tool_line: None,
                prev_tool_status: None,
                task_notification_kind: None,
                any_tool_used: false,
                has_post_tool_text: false,
                streaming_rollover_frozen_msg_ids: Vec::new(),
            },
        );
        assert_eq!(outcome, WatcherProgressOutcome::Saved);

        let persisted = loaded_row(temp.path(), channel_id);
        assert_eq!(persisted.full_response, "hello world");
        assert_eq!(persisted.response_sent_offset, 11);
        assert_eq!(
            persisted.last_offset, 200,
            "last_offset must be preserved at the concurrently-advanced value, NOT clobbered to 100"
        );
    }

    /// A stale watcher terminal commit must exercise the real identity gate and
    /// return `Skipped` without modifying the newer row. The separate outcome
    /// routing tests verify the operator-visible WARN for this typed result.
    #[test]
    fn watcher_terminal_commit_identity_mismatch_skips_without_clobbering_newer_row() {
        let temp = TempDir::new().unwrap();
        let channel_id = 50_250_001;
        let session = "AgentDesk-claude-5025";
        let stale = seed_watcher_stream_state(temp.path(), channel_id, session, "old body", 100);
        let stale_identity = InflightTurnIdentity::from_state(&stale);

        let mut newer = stale.clone();
        newer.user_msg_id = stale.user_msg_id + 1;
        newer.current_msg_id = stale.current_msg_id + 1;
        newer.full_response = "new turn body".to_string();
        newer.response_sent_offset = 0;
        newer.terminal_delivery_committed = false;
        force_write_state(temp.path(), &newer);

        let outcome = commit_watcher_terminal_delivery_locked_in_root(
            temp.path(),
            &ProviderKind::Claude,
            channel_id,
            &stale_identity,
            session,
            WatcherTerminalCommitPatch {
                full_response: "delivered old body".to_string(),
                last_offset: 256,
                last_watcher_relayed_offset: Some(64),
                last_watcher_relayed_generation_mtime_ns: Some(9),
                ends_turn: true,
            },
        );

        assert_eq!(outcome, WatcherTerminalCommitOutcome::Skipped);
        let persisted = loaded_row(temp.path(), channel_id);
        assert_eq!(persisted.user_msg_id, newer.user_msg_id);
        assert_eq!(persisted.full_response, "new turn body");
        assert!(!persisted.terminal_delivery_committed);
    }

    /// A same-turn full reset (empty body, `response_sent_offset`→0) must not be
    /// enforce-skipped, so the re-streamed answer survives.
    #[test]
    fn authority_on_permits_legit_retry_reset_3933() {
        // Share the panic-hook serialization the other tripwire tests use.
        let _serialized = monotonic_3358_test_mutex()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let temp = TempDir::new().unwrap();
        let channel_id = 39_330_101;
        // Existing on-disk row: a streamed answer with an advanced frontier.
        let mut reset = seed_watcher_stream_state(
            temp.path(),
            channel_id,
            "AgentDesk-claude-3933a",
            "streamed answer body",
            120,
        );
        // The full reset rewinds the SAME turn to re-stream from empty.
        reset.full_response = String::new();
        reset.response_sent_offset = 0;
        let provider = ProviderKind::Claude;
        let path = inflight_state_path(temp.path(), &provider, channel_id);

        let verdict = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            validate_inflight_state_for_save(
                temp.path(),
                &path,
                &reset,
                "src/services/discord/inflight.rs:test",
            )
        }));
        // The reset is a same-turn backward move. The debug tripwire relaxes ONLY
        // for an enforce-SKIP, and this write is PERMITTED (not skipped), so in
        // debug it fires — the panic itself witnesses "permitted, not
        // enforce-skipped" (a wrongly-blocked reset would relax the tripwire and
        // return `false` WITHOUT panicking, failing this assert). In release the
        // tripwire is compiled out, `validate` returns `true`, and the reset
        // persists end-to-end.
        match verdict {
            Ok(permitted) => {
                assert!(
                    permitted,
                    "authority-ON must PERMIT the legitimate retry reset, not enforce-skip it"
                );
                save_inflight_state_in_root(temp.path(), &reset).unwrap();
                let persisted = loaded_row(temp.path(), channel_id);
                assert!(
                    persisted.full_response.is_empty(),
                    "the permitted retry reset must persist (cleared body survives the re-stream)"
                );
                assert_eq!(persisted.response_sent_offset, 0);
            }
            Err(_) => assert!(
                cfg!(debug_assertions),
                "a panic is only expected from the debug tripwire on the permitted backward move"
            ),
        }
    }

    /// #3933 (release-path coverage): a GENUINE stale-snapshot backward regression
    /// — a NON-EMPTY body moving the frontier back for the SAME turn — must STILL
    /// be enforce-skipped. The reset carve-out must not weaken
    /// the real guard, so the committed answer already on disk survives untouched.
    /// The skipped case is exactly what the #3933 tripwire relaxation exempts, so
    /// this runs cleanly (no panic) even in debug builds.
    #[test]
    fn authority_on_still_skips_nonempty_stale_backward_write_3933() {
        let temp = TempDir::new().unwrap();
        let channel_id = 39_330_102;
        let committed_body = "the full committed answer";
        let streamed = seed_watcher_stream_state(
            temp.path(),
            channel_id,
            "AgentDesk-claude-3933b",
            committed_body,
            200,
        );
        // A stale snapshot for the SAME turn: non-empty but SHORTER body, backward
        // rso and last_offset. NOT the reset signature (the body is non-empty).
        let mut stale = streamed.clone();
        stale.full_response = "stale".to_string();
        stale.response_sent_offset = 3;
        stale.last_offset = 50;
        let provider = ProviderKind::Claude;
        let path = inflight_state_path(temp.path(), &provider, channel_id);

        assert!(
            !validate_inflight_state_for_save(
                temp.path(),
                &path,
                &stale,
                "src/services/discord/inflight.rs:test",
            ),
            "authority-ON must still enforce-skip a non-empty stale backward write"
        );
        // Driving the honor path, the committed body on disk must survive untouched.
        save_inflight_state_in_root(temp.path(), &stale).unwrap();
        let persisted = loaded_row(temp.path(), channel_id);
        assert_eq!(
            persisted.full_response, committed_body,
            "the enforce-skipped stale write must not clobber the committed answer"
        );
        assert_eq!(persisted.response_sent_offset, committed_body.len());
    }

    // ---- #3077: typed status-panel ownership write tests ----

    /// Seeds a single inflight row in `root` and returns it. `user_msg_id` /
    /// `current_msg_id` / `status_message_id` are caller-controlled so the
    /// guard semantics can be exercised.
    fn status_panel_test_state(
        channel_id: u64,
        user_msg_id: u64,
        current_msg_id: u64,
        tmux_session_name: Option<&str>,
        status_message_id: Option<u64>,
    ) -> InflightTurnState {
        serde_json::from_value(serde_json::json!({
            "version": 9,
            "provider": "claude",
            "channel_id": channel_id,
            "channel_name": "adk-claude",
            "request_owner_user_id": user_msg_id,
            "user_msg_id": user_msg_id,
            "current_msg_id": current_msg_id,
            "current_msg_len": 0,
            "status_message_id": status_message_id,
            "user_text": "hello",
            "source": "text",
            "session_id": "session-1",
            "tmux_session_name": tmux_session_name,
            "output_path": "/tmp/out.jsonl",
            "input_fifo_path": "/tmp/in.fifo",
            "last_offset": 0,
            "full_response": "",
            "response_sent_offset": 0,
            "started_at": "2026-01-01 00:00:00",
            "updated_at": "2026-01-01 00:00:00"
        }))
        .expect("status-panel test inflight state")
    }

    fn seed_status_panel_state(
        root: &Path,
        channel_id: u64,
        user_msg_id: u64,
        current_msg_id: u64,
        tmux_session_name: Option<&str>,
        status_message_id: Option<u64>,
    ) -> InflightTurnState {
        let state = status_panel_test_state(
            channel_id,
            user_msg_id,
            current_msg_id,
            tmux_session_name,
            status_message_id,
        );
        save_inflight_state_in_root(root, &state).expect("seed inflight state");
        state
    }

    // ---- #3351: relay-placeholder (`current_msg_id`) compare-and-clear ----

    fn loaded_current_msg_id(root: &Path, channel_id: u64) -> Option<u64> {
        saved_rows(root, &ProviderKind::Claude)
            .into_iter()
            .find(|s| s.channel_id == channel_id)
            .map(|s| s.current_msg_id)
    }

    #[test]
    fn clear_current_msg_if_matches_clears_on_match() {
        let temp = TempDir::new().unwrap();
        seed_status_panel_state(
            temp.path(),
            7201,
            10,
            5555,
            Some("AgentDesk-claude-a"),
            None,
        );

        let cleared = clear_current_msg_if_matches_in_root(
            temp.path(),
            &ProviderKind::Claude,
            7201,
            5555,
            Some("AgentDesk-claude-a"),
        );

        assert!(cleared);
        assert_eq!(loaded_current_msg_id(temp.path(), 7201), Some(0));
    }

    #[test]
    fn clear_current_msg_if_matches_preserves_newer_turn_on_mismatch() {
        let temp = TempDir::new().unwrap();
        // A newer turn already advanced `current_msg_id` to 9999; a stale actor
        // asking to clear 5555 must not touch it. A zero msg_id never matches.
        seed_status_panel_state(
            temp.path(),
            7202,
            10,
            9999,
            Some("AgentDesk-claude-a"),
            None,
        );

        assert!(!clear_current_msg_if_matches_in_root(
            temp.path(),
            &ProviderKind::Claude,
            7202,
            5555,
            None,
        ));
        assert!(!clear_current_msg_if_matches_in_root(
            temp.path(),
            &ProviderKind::Claude,
            7202,
            0,
            None,
        ));
        assert_eq!(loaded_current_msg_id(temp.path(), 7202), Some(9999));
    }

    #[test]
    fn runtime_kind_round_trips_and_direct_tui_has_no_fifo_requirement() {
        let temp = TempDir::new().unwrap();
        let mut state = InflightTurnState::new(
            ProviderKind::Claude,
            77,
            Some("adk-claude".to_string()),
            7,
            8,
            99,
            "hello".to_string(),
            Some("session-1".to_string()),
            Some("AgentDesk-claude-adk-claude".to_string()),
            Some("/tmp/claude-transcript.jsonl".to_string()),
            None,
            12,
        );
        state.runtime_kind = Some(RuntimeHandoffKind::ClaudeTui);

        save_inflight_state_in_root(temp.path(), &state).expect("save inflight state");

        let loaded = saved_rows(temp.path(), &ProviderKind::Claude);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].runtime_kind, Some(RuntimeHandoffKind::ClaudeTui));
        assert_eq!(
            loaded[0].runtime_kind_for_recovery(),
            RuntimeHandoffKind::ClaudeTui
        );
        assert!(loaded[0].input_fifo_path.is_none());
        assert!(!loaded[0].runtime_kind_for_recovery().requires_input_fifo());
    }

    /// #2235: legacy v7 rows have NO `runtime_kind` field on disk at all.
    /// These must deserialize with `runtime_kind = None` AND
    /// `runtime_kind_unknown_on_disk = false`, so the recovery silent-skip
    /// guard does not regress legacy recovery flows that depend on the
    /// `runtime_kind_for_recovery` heuristic.
    #[test]
    fn inflight_legacy_v7_row_with_absent_runtime_kind_recovers_via_heuristic() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join(ProviderKind::Claude.as_str());
        std::fs::create_dir_all(&dir).unwrap();

        let valid_state = InflightTurnState::new(
            ProviderKind::Claude,
            555,
            Some("adk-claude".to_string()),
            7,
            8,
            99,
            "hello".to_string(),
            None,
            Some("AgentDesk-claude-adk-claude".to_string()),
            Some("/tmp/out.jsonl".to_string()),
            Some("/tmp/in.fifo".to_string()),
            0,
        );
        let mut value = serde_json::to_value(&valid_state).unwrap();
        // Strip the runtime_kind field entirely to mimic an on-disk legacy
        // v7 row from before #2213.
        value.as_object_mut().unwrap().remove("runtime_kind");
        value["version"] = serde_json::Value::Number(serde_json::Number::from(7u32));
        let path = dir.join("555.json");
        std::fs::write(&path, serde_json::to_string(&value).unwrap()).unwrap();

        let loaded = saved_rows(temp.path(), &ProviderKind::Claude);
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0].runtime_kind.is_none());
        assert!(
            !loaded[0].runtime_kind_unknown_on_disk,
            "absent-field legacy v7 rows must not look like a forward-unknown row"
        );
        assert_eq!(loaded[0].version, 7);
    }

    /// #2235: when an on-disk row has `runtime_kind = None` (legacy pre-v8
    /// row or a future variant this binary doesn't know about) the
    /// `runtime_kind_for_recovery` heuristic must still pick a deterministic
    /// kind. The recovery engine layered on top of this then uses
    /// `state.runtime_kind.is_none()` to switch the missing-FIFO branch to a
    /// silent debug-skip — exercised here at the data-model layer.
    #[test]
    fn inflight_unknown_runtime_kind_falls_back_without_panic() {
        let temp = TempDir::new().unwrap();
        let mut state = InflightTurnState::new(
            ProviderKind::Claude,
            66,
            Some("adk-claude".to_string()),
            7,
            8,
            99,
            "hello".to_string(),
            None,
            Some("AgentDesk-claude-adk-claude".to_string()),
            Some("/tmp/out.jsonl".to_string()),
            None,
            0,
        );
        // Simulate the pre-v8 / unknown-runtime case: no stamped runtime_kind
        // and no FIFO path. `runtime_kind_for_recovery` should fall back to
        // ClaudeTui because tmux/output are present, allowing recovery to
        // skip silently rather than synthesizing a missing-FIFO notice.
        state.runtime_kind = None;
        state.input_fifo_path = None;

        save_inflight_state_in_root(temp.path(), &state).expect("save inflight state");

        let loaded = saved_rows(temp.path(), &ProviderKind::Claude);
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0].runtime_kind.is_none());
        assert_eq!(
            loaded[0].runtime_kind_for_recovery(),
            RuntimeHandoffKind::ClaudeTui
        );
    }

    fn build_inflight_for_guard_tests(
        provider: ProviderKind,
        channel_id: u64,
        user_msg_id: u64,
    ) -> InflightTurnState {
        InflightTurnState::new(
            provider,
            channel_id,
            Some("adk".to_string()),
            42,          // request_owner_user_id
            user_msg_id, // user_msg_id
            user_msg_id, // current_msg_id — only needs to be a stable placeholder id
            "user prompt".to_string(),
            None,
            Some("AgentDesk-claude-adk".to_string()),
            Some("/tmp/out.jsonl".to_string()),
            Some("/tmp/in.fifo".to_string()),
            0,
        )
    }

    /// Rebind-origin guards need genuine id-0 rows: a rebind origin is
    /// `user_msg_id == 0` by construction (`build_external_adopted_inflight_state`).
    fn build_rebind_guard_row(
        provider: ProviderKind,
        channel_id: u64,
        rebind_origin: bool,
    ) -> InflightTurnState {
        let mut state = build_inflight_for_guard_tests(provider, channel_id, 0);
        state.rebind_origin = rebind_origin;
        state.turn_start_offset = Some(0);
        state.set_relay_owner_kind(RelayOwnerKind::Watcher);
        state
    }

    /// #2427 D/A wire — happy path. When the on-disk inflight has a
    /// matching `user_msg_id` and is neither a planned-restart marker
    /// nor a rebind origin, the explicit signal removes it.
    #[test]
    fn clear_inflight_state_if_matches_removes_matching_turn() {
        let temp = TempDir::new().unwrap();
        let state = build_inflight_for_guard_tests(ProviderKind::Claude, 321, 777);
        let user_msg_id = state.user_msg_id;
        save_inflight_state_in_root(temp.path(), &state).unwrap();

        let outcome = clear_inflight_state_if_matches_in_root(
            temp.path(),
            &ProviderKind::Claude,
            321,
            user_msg_id,
        );
        assert_eq!(outcome, GuardedClearOutcome::Cleared);
        assert!(saved_rows(temp.path(), &ProviderKind::Claude).is_empty());
    }

    /// #3041 P1-3 (Part a, B1): the identity-guarded save must NOT let a stale write
    /// clobber a NEWER turn that has taken over the inflight row (e.g. a fast
    /// follow-up turn on the same channel between the watcher's compute and its
    /// write). A mismatched identity yields `SuccessorOwned` and the newer turn's
    /// row is preserved. (The frame-carried B1 commit fence removed the racy
    /// delegated-terminal-end inflight persist; this keeps the generic guard covered
    /// via a still-live field.)
    #[test]
    fn identity_guarded_save_rejects_stale_write_against_newer_turn() {
        let temp = TempDir::new().unwrap();
        // The original turn (user_msg_id = 100).
        let original = build_inflight_for_guard_tests(ProviderKind::Claude, 321, 100);
        let original_identity = InflightTurnIdentity::from_state(&original);

        // A NEWER turn (distinct user_msg_id) now owns the row on disk.
        let mut newer = build_inflight_for_guard_tests(ProviderKind::Claude, 321, 200);
        // Pin nonce + started_at so user_msg_id is the ONLY differing axis; otherwise the
        // completion_preserve nonce check (or a 1s started_at tick) rejects first and masks it.
        newer.turn_nonce = original.turn_nonce.clone();
        newer.started_at = original.started_at.clone();
        save_inflight_state_in_root(temp.path(), &newer).unwrap();

        // Stale write under the OLD identity → must be rejected, leaving the newer
        // turn intact.
        let mut stale_persist = original.clone();
        stale_persist.last_watcher_relayed_offset = Some(256);
        let outcome = save_inflight_state_if_matches_identity_in_root(
            temp.path(),
            &stale_persist,
            &original_identity,
            original.turn_start_offset,
        );
        assert!(outcome.is_identity_mismatch_legacy());

        let rows = saved_rows(temp.path(), &ProviderKind::Claude);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].user_msg_id, 200, "newer turn must be preserved");
        assert_eq!(
            rows[0].last_watcher_relayed_offset, None,
            "the newer turn must NOT inherit the old turn's stale write"
        );
    }

    #[test]
    fn tmux_response_guard_clears_matching_delivered_idle_relay() {
        let temp = TempDir::new().unwrap();
        let mut state = build_inflight_for_guard_tests(ProviderKind::Claude, 321, 100);
        state.full_response = "done from idle relay".to_string();
        save_inflight_state_in_root(temp.path(), &state).unwrap();

        let outcome = clear_inflight_state_if_matches_tmux_response_in_root(
            temp.path(),
            &ProviderKind::Claude,
            321,
            "AgentDesk-claude-adk",
            "done from idle relay",
        );

        assert_eq!(outcome, GuardedClearOutcome::Cleared);
        assert!(saved_rows(temp.path(), &ProviderKind::Claude).is_empty());
    }

    #[test]
    fn identity_guard_preserves_same_named_respawn() {
        let temp = TempDir::new().unwrap();
        let mut old_turn = build_inflight_for_guard_tests(ProviderKind::Claude, 321, 100);
        old_turn.started_at = "2026-05-17 10:00:00".to_string();
        save_inflight_state_in_root(temp.path(), &old_turn).unwrap();
        let old_identity = InflightTurnIdentity::from_state(&old_turn);

        // Same user_msg_id on purpose: only started_at tells the respawned turn apart.
        let mut fresh_turn = build_inflight_for_guard_tests(ProviderKind::Claude, 321, 100);
        fresh_turn.started_at = "2026-05-17 10:00:05".to_string();
        fresh_turn.user_text = "fresh prompt".to_string();
        save_inflight_state_in_root(temp.path(), &fresh_turn).unwrap();

        let outcome = clear_inflight_state_if_matches_identity_in_root(
            temp.path(),
            &ProviderKind::Claude,
            321,
            &old_identity,
        );
        assert_eq!(outcome, GuardedClearOutcome::UserMsgMismatch);

        let still_there = saved_rows(temp.path(), &ProviderKind::Claude);
        assert_eq!(still_there.len(), 1);
        assert_eq!(still_there[0].started_at, "2026-05-17 10:00:05");
        assert_eq!(
            still_there[0].tmux_session_name, old_turn.tmux_session_name,
            "test must cover same-named respawn"
        );
    }

    // #3419 R3 (codex MEDIUM): the plain identity-guarded clear must use the SAME
    // key as the timeout decision, which compares the FULL `InflightTurnIdentity`
    // (including `turn_start_offset`). Two rows that share user_msg_id + started_at
    // + tmux_session_name but differ only by `turn_start_offset` are DIFFERENT
    // turns (the offset disambiguates consecutive same-second turns). Clearing
    // against the OTHER offset must no-op so a stale clear cannot wipe the live
    // row. Dropping `turn_start_offset` from `matches_state` reopens this TOCTOU
    // and breaks this test.
    #[test]
    fn identity_guard_clear_respects_turn_start_offset() {
        let temp = TempDir::new().unwrap();
        let on_disk = build_inflight_for_guard_tests(ProviderKind::Claude, 321, 100);
        save_inflight_state_in_root(temp.path(), &on_disk).unwrap();

        // Same user_msg_id + started_at + session, but a DIFFERENT turn_start_offset.
        let mut stale_offset_identity = InflightTurnIdentity::from_state(&on_disk);
        assert_ne!(
            stale_offset_identity.turn_start_offset,
            Some(999),
            "guard fixture must differ from the probed offset"
        );
        stale_offset_identity.turn_start_offset = Some(999);

        let outcome = clear_inflight_state_if_matches_identity_in_root(
            temp.path(),
            &ProviderKind::Claude,
            321,
            &stale_offset_identity,
        );
        assert_eq!(
            outcome,
            GuardedClearOutcome::UserMsgMismatch,
            "an offset-only-diff identity must NOT clear the live row"
        );
        let still_there = saved_rows(temp.path(), &ProviderKind::Claude);
        assert_eq!(
            still_there.len(),
            1,
            "the live row survives the stale clear"
        );
        assert_eq!(still_there[0].turn_start_offset, on_disk.turn_start_offset);

        // Sanity: the matching offset DOES clear (the key is offset-sensitive, not
        // offset-blind).
        let matching_identity = InflightTurnIdentity::from_state(&on_disk);
        assert_eq!(
            clear_inflight_state_if_matches_identity_in_root(
                temp.path(),
                &ProviderKind::Claude,
                321,
                &matching_identity,
            ),
            GuardedClearOutcome::Cleared,
            "the exact-offset identity clears the row"
        );
        assert!(saved_rows(temp.path(), &ProviderKind::Claude).is_empty());
    }

    // #3358: pin the EXACT incident at the save level. The synthetic inflight's
    // birth offset is the relay-cursor base AND the `turn_start_offset` identity
    // key (`InflightTurnState::new`: turn_start_offset == last_offset, rso == 0).
    //

    #[test]
    fn identity_heartbeat_refresh_rejects_backward_offset_same_identity() {
        // #3017 I6 (last_offset_monotonic): a backward watermark write for the
        // SAME turn identity is rejected so a stale transcript tail cannot be
        // replayed; the on-disk offset is left untouched.
        let temp = TempDir::new().unwrap();
        let mut state = build_inflight_for_guard_tests(ProviderKind::Claude, 321, 100);
        state.last_offset = 200;
        let identity = InflightTurnIdentity::from_state(&state);
        let output_path = state.output_path.clone().expect("test output path");
        save_inflight_state_in_root(temp.path(), &state).unwrap();

        let refreshed = refresh_inflight_last_offset_if_matches_identity_in_root(
            temp.path(),
            &ProviderKind::Claude,
            321,
            &identity,
            state.turn_start_offset,
            &output_path,
            Some(state.current_msg_id),
            150,
            RelayOwnerKind::StandbyRelay,
        );

        assert!(!refreshed);
        let loaded = saved_rows(temp.path(), &ProviderKind::Claude);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].last_offset, 200);
    }

    #[test]
    fn synthetic_lagging_birth_reproduces_backward_regression_3358() {
        let _serialized = monotonic_3358_test_mutex()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        // REPRODUCE: a lagging birth re-claim over the committed frontier is a
        // same-identity backward write that trips the monotonicity guard. This is
        // the pre-fix incident; it MUST still be flagged so the guard's protective
        // value is preserved for genuine regressions.
        let temp = TempDir::new().unwrap();
        let relay_last_offset: u64 = 2_821_677; // lagging birth (pre-fix).
        let committed_frontier: u64 = 2_838_484; // watcher confirmed delivery.

        // On-disk row: SAME identity as the lagging birth, last_offset already at
        // the committed frontier (the watcher advanced it forward).
        let mut on_disk = build_synth_3358(relay_last_offset);
        on_disk.full_response = "X".repeat(20_000);
        on_disk.response_sent_offset = 18_000;
        on_disk.last_offset = committed_frontier;
        save_inflight_state_in_root(temp.path(), &on_disk).unwrap();

        // Lagging-birth re-claim: turn_start_offset == last_offset == lagging
        // (2821677), rso == 0 — BACKWARD vs the committed frontier, same identity.
        let lagging_reseed = build_synth_3358(relay_last_offset);
        assert_eq!(lagging_reseed.turn_start_offset, Some(relay_last_offset));
        let lag = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            validate_inflight_state_for_save(
                temp.path(),
                &inflight_state_path(temp.path(), &ProviderKind::Claude, 321),
                &lagging_reseed,
                "src/services/discord/inflight.rs:test",
            );
        }));
        assert!(
            lag.is_err() || cfg!(not(debug_assertions)),
            "lagging-birth re-claim must trip the monotonicity guard (incident + genuine-regression witness)"
        );
    }

    #[test]
    fn validate_save_allows_backward_last_offset_for_fresh_turn() {
        // #3017 I6: a DIFFERENT turn identity lowering last_offset is exempt —
        // the save path must not flag a legit fresh-turn reset.
        let temp = TempDir::new().unwrap();
        let mut existing = build_inflight_for_guard_tests(ProviderKind::Claude, 321, 100);
        existing.last_offset = 300;
        save_inflight_state_in_root(temp.path(), &existing).unwrap();

        let provider = ProviderKind::Claude;
        let path = inflight_state_path(temp.path(), &provider, 321);

        let mut fresh = build_inflight_for_guard_tests(ProviderKind::Claude, 321, 101);
        fresh.last_offset = 10;

        // No panic — different identity is exempt from the monotonic clamp.
        // #3089 B3: a permitted save returns `true` (write proceeds). This pins
        // the happy-path verdict so a mutation flipping the default to `false`
        // (which would silently drop legit fresh-turn writes) is caught.
        let permitted = validate_inflight_state_for_save(
            temp.path(),
            &path,
            &fresh,
            "src/services/discord/inflight.rs:test",
        );
        assert!(permitted);
    }

    #[test]
    fn validate_save_allows_response_sent_offset_reset_for_fresh_turn() {
        // #3154: a DIFFERENT turn identity resetting response_sent_offset to 0
        // (as InflightTurnState::new does) is exempt — the save path must not
        // flag a legit new-turn reset as a backward regression.
        let temp = TempDir::new().unwrap();
        let mut existing = build_inflight_for_guard_tests(ProviderKind::Claude, 321, 100);
        existing.full_response = "prior turn output".to_string();
        existing.response_sent_offset = 12; // prior turn had N > 0
        save_inflight_state_in_root(temp.path(), &existing).unwrap();

        let provider = ProviderKind::Claude;
        let path = inflight_state_path(temp.path(), &provider, 321);

        // A fresh turn: new user_msg_id AND a new turn_start_offset, with
        // response_sent_offset reset to 0 (the InflightTurnState::new default).
        let mut fresh = build_inflight_for_guard_tests(ProviderKind::Claude, 321, 101);
        fresh.turn_start_offset = Some(99);
        assert_eq!(fresh.response_sent_offset, 0);

        // No panic — different identity is exempt from the monotonic clamp.
        validate_inflight_state_for_save(
            temp.path(),
            &path,
            &fresh,
            "src/services/discord/inflight.rs:test",
        );
    }

    #[test]
    fn guarded_clear_and_save_race_preserves_fresh_state() {
        let temp = TempDir::new().unwrap();
        let root = std::sync::Arc::new(temp.path().to_path_buf());

        for iteration in 0..20 {
            let mut old_turn = build_inflight_for_guard_tests(ProviderKind::Codex, 777, 100);
            old_turn.started_at = format!("2026-05-17 10:00:{iteration:02}");
            save_inflight_state_in_root(root.as_ref(), &old_turn).unwrap();
            let old_identity = InflightTurnIdentity::from_state(&old_turn);

            // Same user_msg_id on purpose: only started_at tells the fresh turn apart.
            let mut fresh_turn = build_inflight_for_guard_tests(ProviderKind::Codex, 777, 100);
            fresh_turn.started_at = format!("2026-05-17 10:01:{iteration:02}");
            fresh_turn.user_text = "fresh prompt".to_string();

            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
            let clear_root = root.clone();
            let clear_barrier = barrier.clone();
            let clear_handle = std::thread::spawn(move || {
                clear_barrier.wait();
                clear_inflight_state_if_matches_identity_in_root(
                    clear_root.as_ref(),
                    &ProviderKind::Codex,
                    777,
                    &old_identity,
                )
            });

            barrier.wait();
            save_inflight_state_in_root(root.as_ref(), &fresh_turn).unwrap();
            let _ = clear_handle.join().expect("clear thread should not panic");

            let loaded = saved_rows(root.as_ref(), &ProviderKind::Codex);
            assert_eq!(loaded.len(), 1);
            assert_eq!(loaded[0].started_at, fresh_turn.started_at);
            assert_eq!(loaded[0].user_text, "fresh prompt");
        }
    }

    /// #3161 (codex P1): the zero-owned guarded clear must NOT delete a NEWER
    /// real (non-zero) owner's row. A zero-id turn finalizing after a non-zero
    /// owner wrote its row yields `UserMsgMismatch` and the row survives.
    #[test]
    fn clear_inflight_state_if_matches_zero_owned_preserves_nonzero_owner() {
        let temp = TempDir::new().unwrap();
        let state = build_inflight_for_guard_tests(ProviderKind::Claude, 9, 4242);
        save_inflight_state_in_root(temp.path(), &state).unwrap();

        let outcome = clear_inflight_state_if_matches_zero_owned_in_root(
            temp.path(),
            &ProviderKind::Claude,
            9,
        );
        assert_eq!(outcome, GuardedClearOutcome::UserMsgMismatch);
        let still_there = saved_rows(temp.path(), &ProviderKind::Claude);
        assert_eq!(still_there.len(), 1);
        assert_eq!(still_there[0].user_msg_id, 4242);
    }

    #[test]
    fn generation_guarded_sweeper_clear_preserves_row_that_progressed_after_snapshot() {
        let temp = TempDir::new().unwrap();
        let snapshot = build_inflight_for_guard_tests(ProviderKind::Claude, 10, 4242);
        save_inflight_state_in_root(temp.path(), &snapshot).unwrap();
        let observed = saved_rows(temp.path(), &ProviderKind::Claude)
            .into_iter()
            .next()
            .unwrap();

        let mut progressed = observed.clone();
        progressed.current_msg_id = progressed.current_msg_id.saturating_add(1);
        progressed.updated_at = "2099-01-01 00:00:01".to_string();
        progressed.save_generation = observed.save_generation.saturating_add(1);
        force_write_state(temp.path(), &progressed);

        let outcome =
            super::clear_store::clear_inflight_state_if_matches_identity_generation_in_root(
                temp.path(),
                &ProviderKind::Claude,
                observed.channel_id,
                &InflightTurnIdentity::from_state(&observed),
                observed.effective_finalizer_turn_id(),
                &observed.updated_at,
                observed.save_generation,
            );

        assert_eq!(outcome, GuardedClearOutcome::UserMsgMismatch);
        let surviving = saved_rows(temp.path(), &ProviderKind::Claude);
        assert_eq!(surviving.len(), 1);
        assert_eq!(surviving[0].save_generation, progressed.save_generation);
        assert_eq!(surviving[0].current_msg_id, progressed.current_msg_id);
    }

    // ---------------------------------------------------------------------
    // #3041 P1-2 (codex P1-2 R3): identity-guarded epilogue re-save. On a
    // delivery-lease `Skip` the watcher (holder) owns the inflight lifecycle
    // and clears the row on its OWN success. The bridge's epilogue must NOT
    // resurrect a holder-cleared row; it must refresh a still-present matching
    // row so retry survives when the holder FAILED.
    // ---------------------------------------------------------------------

    /// Skip → holder SUCCEEDED and cleared inflight (no row on disk). The bridge
    /// epilogue's identity-guarded save must NOT resurrect it (`Missing`) — no
    /// stale leak.
    #[test]
    fn skip_save_does_not_resurrect_holder_cleared_inflight() {
        let temp = TempDir::new().unwrap();
        // The holder already removed the row on its success path → nothing on disk.
        let state = build_inflight_for_guard_tests(ProviderKind::Claude, 321, 777);
        let expected = InflightTurnIdentity::from_state(&state);

        let outcome = save_inflight_state_if_matches_identity_in_root(
            temp.path(),
            &state,
            &expected,
            state.turn_start_offset,
        );

        assert_eq!(
            outcome,
            GuardedSaveOutcome::RowAbsent,
            "holder-cleared inflight must NOT be resurrected by the bridge skip epilogue"
        );
        assert!(
            saved_rows(temp.path(), &ProviderKind::Claude).is_empty(),
            "no row may be recreated for an already-delivered turn"
        );
    }

    #[test]
    fn existing_rebind_adoption_merges_into_fresh_on_disk_row() {
        let temp = crate::config::TestRuntimeRootGuard::new();
        let mut on_disk = build_inflight_for_guard_tests(ProviderKind::Claude, 323, 777);
        on_disk.current_msg_id = 778;
        save_inflight_state_in_root(temp.path(), &on_disk).unwrap();

        let expected = InflightTurnIdentity::from_state(&on_disk);
        let mut adopted = on_disk.clone();
        adopted.tmux_session_name = Some("AgentDesk-claude-adk-restored".to_string());
        adopted.output_path = Some("/tmp/restored-output.jsonl".to_string());
        adopted.input_fifo_path = Some("/tmp/restored-input.fifo".to_string());
        adopted.set_relay_owner_kind(RelayOwnerKind::Watcher);

        let mut progressed = on_disk.clone();
        progressed.last_offset = 4096;
        progressed.last_watcher_relayed_offset = Some(2048);
        progressed.full_response = "newer streamed text".to_string();
        save_inflight_state_in_root(temp.path(), &progressed).unwrap();

        let outcome = save_existing_inflight_rebind_adoption_if_matches_identity_in_root(
            temp.path(),
            &adopted,
            &expected,
            on_disk.turn_start_offset,
        );

        assert_eq!(outcome, GuardedSaveOutcome::Saved);
        let rows = saved_rows(temp.path(), &ProviderKind::Claude);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].tmux_session_name.as_deref(),
            Some("AgentDesk-claude-adk-restored")
        );
        assert_eq!(
            rows[0].output_path.as_deref(),
            Some("/tmp/restored-output.jsonl")
        );
        assert_eq!(
            rows[0].input_fifo_path.as_deref(),
            Some("/tmp/restored-input.fifo")
        );
        assert_eq!(
            rows[0].effective_relay_owner_kind(),
            RelayOwnerKind::Watcher
        );
        assert_eq!(rows[0].last_offset, 4096);
        assert_eq!(rows[0].last_watcher_relayed_offset, Some(2048));
        assert_eq!(rows[0].full_response, "newer streamed text");
    }

    #[test]
    fn existing_rebind_adoption_with_offset_rebase_persists_normalized_cursor_base() {
        let temp = crate::config::TestRuntimeRootGuard::new();
        let mut on_disk = build_inflight_for_guard_tests(ProviderKind::Codex, 324, 777);
        on_disk.current_msg_id = 778;
        on_disk.set_restart_mode(InflightRestartMode::DrainRestart);
        on_disk.output_path = Some("/tmp/raw-rollout.jsonl".to_string());
        on_disk.last_offset = 4096;
        on_disk.turn_start_offset = Some(1024);
        on_disk.last_watcher_relayed_offset = Some(2048);
        on_disk.last_watcher_relayed_generation_mtime_ns = Some(9);
        on_disk.full_response = "already relayed text".to_string();
        save_inflight_state_in_root(temp.path(), &on_disk).unwrap();

        let expected = InflightTurnIdentity::from_state(&on_disk);
        let mut adopted = on_disk.clone();
        adopted.tmux_session_name = Some("AgentDesk-codex-adk-restored".to_string());
        adopted.output_path = Some("/tmp/normalized-rebind.jsonl".to_string());
        adopted.input_fifo_path = None;
        adopted.last_offset = 0;
        adopted.turn_start_offset = Some(0);
        adopted.last_watcher_relayed_offset = None;
        adopted.last_watcher_relayed_generation_mtime_ns = None;
        adopted.set_relay_owner_kind(RelayOwnerKind::Watcher);

        let outcome =
            save_existing_inflight_rebind_adoption_with_offset_rebase_if_matches_identity_in_root(
                temp.path(),
                &adopted,
                &expected,
                on_disk.turn_start_offset,
                on_disk.last_offset,
            );

        assert_eq!(outcome, GuardedSaveOutcome::Saved);
        let rows = saved_rows(temp.path(), &ProviderKind::Codex);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].tmux_session_name.as_deref(),
            Some("AgentDesk-codex-adk-restored")
        );
        assert_eq!(
            rows[0].output_path.as_deref(),
            Some("/tmp/normalized-rebind.jsonl")
        );
        assert_eq!(rows[0].last_offset, 0);
        assert_eq!(rows[0].turn_start_offset, Some(0));
        assert_eq!(rows[0].last_watcher_relayed_offset, None);
        assert_eq!(rows[0].last_watcher_relayed_generation_mtime_ns, None);
        assert_eq!(rows[0].full_response, "already relayed text");
        assert_eq!(
            rows[0].effective_relay_owner_kind(),
            RelayOwnerKind::Watcher
        );
    }

    #[test]
    fn clear_rebind_origin_identity_clears_matching_synthetic_row() {
        let temp = crate::config::TestRuntimeRootGuard::new();
        let state = build_rebind_guard_row(ProviderKind::Codex, 326, true);
        save_inflight_state_in_root(temp.path(), &state).unwrap();

        let expected = InflightTurnIdentity::from_state(&state);
        // #5880 fixture regression tripwire: these guards are only meaningful
        // on genuine id-0 rows (a rebind origin is id-0 by construction).
        assert_eq!(expected.user_msg_id, 0, "rebind guard row must be id-0");
        let outcome = clear_rebind_origin_inflight_state_if_matches_identity_in_root(
            temp.path(),
            &ProviderKind::Codex,
            state.channel_id,
            &expected,
            state.turn_nonce.as_deref(),
        );

        assert_eq!(outcome, GuardedClearOutcome::Cleared);
        assert!(saved_rows(temp.path(), &ProviderKind::Codex).is_empty());
    }

    #[test]
    fn tmux_response_guard_preserves_new_turn_with_different_response() {
        let temp = TempDir::new().unwrap();
        let mut state = build_inflight_for_guard_tests(ProviderKind::Claude, 321, 101);
        state.full_response = String::new();
        save_inflight_state_in_root(temp.path(), &state).unwrap();

        let outcome = clear_inflight_state_if_matches_tmux_response_in_root(
            temp.path(),
            &ProviderKind::Claude,
            321,
            "AgentDesk-claude-adk",
            "previous idle relay response",
        );

        assert_eq!(outcome, GuardedClearOutcome::UserMsgMismatch);
        let still_there = saved_rows(temp.path(), &ProviderKind::Claude);
        assert_eq!(still_there.len(), 1);
        assert_eq!(still_there[0].user_msg_id, 101);
    }

    #[test]
    fn existing_rebind_adoption_persists_paths_for_planned_restart() {
        let temp = crate::config::TestRuntimeRootGuard::new();
        let mut on_disk = build_inflight_for_guard_tests(ProviderKind::Claude, 321, 777);
        on_disk.current_msg_id = 778;
        on_disk.set_restart_mode(InflightRestartMode::DrainRestart);
        save_inflight_state_in_root(temp.path(), &on_disk).unwrap();

        let expected = InflightTurnIdentity::from_state(&on_disk);
        let mut adopted = on_disk.clone();
        adopted.tmux_session_name = Some("AgentDesk-claude-adk-restored".to_string());
        adopted.output_path = Some("/tmp/restored-output.jsonl".to_string());
        adopted.input_fifo_path = Some("/tmp/restored-input.fifo".to_string());
        adopted.set_relay_owner_kind(RelayOwnerKind::Watcher);

        let outcome = save_existing_inflight_rebind_adoption_if_matches_identity_in_root(
            temp.path(),
            &adopted,
            &expected,
            on_disk.turn_start_offset,
        );

        assert_eq!(outcome, GuardedSaveOutcome::Saved);
        let rows = saved_rows(temp.path(), &ProviderKind::Claude);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].tmux_session_name.as_deref(),
            Some("AgentDesk-claude-adk-restored")
        );
        assert_eq!(
            rows[0].output_path.as_deref(),
            Some("/tmp/restored-output.jsonl")
        );
        assert_eq!(
            rows[0].input_fifo_path.as_deref(),
            Some("/tmp/restored-input.fifo")
        );
        assert_eq!(
            rows[0].effective_relay_owner_kind(),
            RelayOwnerKind::Watcher
        );
        assert_eq!(
            rows[0].restart_mode,
            Some(InflightRestartMode::DrainRestart)
        );
    }

    /// After a same-turn full reset (full_response="", response_sent_offset=0),
    /// a streaming write that itself
    /// carries the reset (empty body) must NOT pull the offset back up via any
    /// blanket max-merge — the patched value is preserved exactly and stays
    /// in-bounds.
    #[test]
    fn watcher_stream_progress_preserves_same_turn_full_reset() {
        let temp = TempDir::new().unwrap();
        let channel_id = 35_580_005;
        let session = "AgentDesk-claude-3558-e";
        let mut state =
            seed_watcher_stream_state(temp.path(), channel_id, session, "first attempt", 100);
        let identity = InflightTurnIdentity::from_state(&state);

        // Legitimate same-turn full reset. A reset lowers full_response/offset to 0 on purpose for the SAME turn
        // identity — the bridge persists it; seed it via a direct write so the
        // intentional backward reset does not trip the test-only monotonic
        // tripwire (the production save records it OBSERVE-ONLY, never skips).
        state.full_response = String::new();
        state.response_sent_offset = 0;
        force_write_state(temp.path(), &state);

        // Watcher streams the retried turn from empty; the patch carries the
        // post-reset body. No blanket max-merge: the offset follows the patch.
        let outcome = persist_watcher_stream_progress_locked_in_root(
            temp.path(),
            &ProviderKind::Claude,
            channel_id,
            Some(&identity),
            session,
            WatcherStreamProgressPatch {
                current_msg_id: Some(43),
                full_response: "retry body".to_string(),
                response_sent_offset: 10,
                current_tool_line: None,
                prev_tool_status: None,
                task_notification_kind: None,
                any_tool_used: false,
                has_post_tool_text: false,
                streaming_rollover_frozen_msg_ids: Vec::new(),
            },
        );
        assert_eq!(outcome, WatcherProgressOutcome::Saved);

        let persisted = loaded_row(temp.path(), channel_id);
        assert_eq!(persisted.full_response, "retry body");
        assert_eq!(
            persisted.response_sent_offset, 10,
            "post-reset offset must follow the patch, not be pulled back up to the pre-reset value"
        );
        assert!(
            persisted.response_sent_offset <= persisted.full_response.len(),
            "response_sent_offset must stay in bounds after a retry reset"
        );
    }

    #[test]
    fn ownerless_external_input_stale_only_for_unowned_pre_placeholder_synthetic_rows() {
        let now_unix = chrono::Utc::now().timestamp();
        let stale_unix = now_unix - (INFLIGHT_STALENESS_THRESHOLD_SECS as i64) - 1;
        let fresh_unix = now_unix - 5;
        let to_local = |unix: i64| {
            chrono::Local
                .timestamp_opt(unix, 0)
                .single()
                .expect("valid local time")
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        };
        let mut state: InflightTurnState = serde_json::from_value(serde_json::json!({
            "version": 9,
            "provider": "codex",
            "channel_id": 42,
            "channel_name": "adk-cdx",
            "request_owner_user_id": 7,
            "user_msg_id": 8,
            "current_msg_id": 0,
            "current_msg_len": 3,
            "user_text": "typed in TUI",
            "source": "text",
            "session_id": null,
            "tmux_session_name": "AgentDesk-codex-adk-cdx",
            "output_path": "/tmp/rollout.jsonl",
            "input_fifo_path": null,
            "last_offset": 0,
            "full_response": "",
            "response_sent_offset": 0,
            "started_at": to_local(stale_unix),
            "updated_at": to_local(stale_unix),
            "terminal_delivery_committed": false,
            "relay_owner_kind": "none",
            "turn_source": "external_input",
            "injected_prompt_message_id": 8
        }))
        .expect("deserialize external-input inflight row");

        assert!(
            ownerless_external_input_inflight_is_stale_at(&state, now_unix),
            "stale bridge-owned synthetic claim without a response placeholder is not live evidence"
        );

        state.updated_at = to_local(fresh_unix);
        assert!(
            !ownerless_external_input_inflight_is_stale_at(&state, now_unix),
            "fresh synthetic rows still block to protect live turns"
        );

        state.restart_mode = Some(InflightRestartMode::DrainRestart);
        assert!(
            ownerless_external_input_inflight_is_stale_at(&state, now_unix),
            "planned-restart rows use started_at because updated_at is rewritten during boot"
        );

        state.restart_mode = None;
        state.updated_at = to_local(stale_unix);
        state.set_relay_owner_kind(RelayOwnerKind::Watcher);
        assert!(
            !ownerless_external_input_inflight_is_stale_at(&state, now_unix),
            "watcher-owned TUI-direct rows have a live relay owner"
        );

        state.set_relay_owner_kind(RelayOwnerKind::None);
        state.current_msg_id = 9002;
        assert!(
            !ownerless_external_input_inflight_is_stale_at(&state, now_unix),
            "rows that already created a Discord response placeholder use terminal recovery paths"
        );
    }
}

#[cfg(test)]
mod rebind_origin_reap_tests {
    //! #3581: bounded reap of abandoned `rebind_origin` orphans.
    //!
    //! The predicate `should_reap_abandoned_rebind_origin` must fire ONLY on the
    //! exact STALL-WATCHDOG orphan signature (rebind_origin + ExternalAdopted +
    //! owner None + user_msg_id 0 + current_msg_id 0 + never-progressed +
    //! never-delivered) AND only once past its deadline OR born in a prior
    //! generation. Every single live/adopted signal (owner, offset advance,
    //! user_msg_id, sent response, planned restart) must independently block the
    //! reap so a genuinely-live rebind is never destroyed (#3154 / #3540
    //! no-regression pins).
    use super::{
        InflightTurnState, REBIND_ORIGIN_DEADLINE_SECS_DEFAULT, RebindReapOutcome, RelayOwnerKind,
        TurnSource, WatcherLiveness, proven_dead_from_signals,
        reap_abandoned_rebind_origin_locked_in_root,
        reap_dead_watcher_rebind_origin_locked_in_root, save_inflight_state_in_root, saved_rows,
        should_reap_abandoned_rebind_origin, should_reap_dead_watcher_rebind_origin,
    };
    use crate::services::platform::tmux::PaneLiveness;
    use crate::services::provider::ProviderKind;
    use tempfile::TempDir;

    /// A bare reapable rebind-origin row: born at offset `last_offset`,
    /// never adopted, never progressed, no owner, deadline default, stamped at
    /// `birth_generation`.
    fn reapable_rebind(
        channel_id: u64,
        last_offset: u64,
        birth_generation: u64,
    ) -> InflightTurnState {
        let mut state = InflightTurnState::new(
            ProviderKind::Codex,
            channel_id,
            Some("adk-cdx".to_string()),
            0, // request_owner
            0, // user_msg_id
            0, // current_msg_id
            "/api/inflight/rebind".to_string(),
            None,
            Some(format!("AgentDesk-codex-adk-cdx-{channel_id}")),
            Some("/tmp/out.jsonl".to_string()),
            Some("/tmp/in.fifo".to_string()),
            last_offset,
        );
        state.rebind_origin = true;
        state.turn_source = TurnSource::ExternalAdopted;
        state.rebind_origin_created_at_unix = Some(super::now_unix());
        state.rebind_origin_deadline_secs = Some(REBIND_ORIGIN_DEADLINE_SECS_DEFAULT);
        state.rebind_origin_birth_generation = Some(birth_generation);
        // `new()` already sets last_offset == turn_start_offset; assert the
        // never-progressed invariant the predicate depends on.
        assert_eq!(state.last_offset, state.turn_start_offset.unwrap());
        state
    }

    const CURRENT_GEN: u64 = 9;
    const PAST_DEADLINE: u64 = REBIND_ORIGIN_DEADLINE_SECS_DEFAULT + 5;
    const WITHIN_DEADLINE: u64 = REBIND_ORIGIN_DEADLINE_SECS_DEFAULT - 5;

    #[test]
    fn reaps_abandoned_rebind_past_deadline() {
        // (a) Born on a non-empty output file (offset > 0), never adopted /
        // progressed, past deadline → reap. This is the exact #3581 wedge row.
        let state = reapable_rebind(1, 4096, CURRENT_GEN);
        assert!(should_reap_abandoned_rebind_origin(
            &state,
            PAST_DEADLINE,
            CURRENT_GEN
        ));
    }

    #[test]
    fn legacy_row_reaps_via_mtime_age() {
        // (e) Legacy row: no created_at / birth_generation stamps. Reaps only
        // via the supplied (file-mtime) age; preserved while within deadline.
        let mut legacy = reapable_rebind(12, 4096, CURRENT_GEN);
        legacy.rebind_origin_created_at_unix = None;
        legacy.rebind_origin_deadline_secs = None; // falls back to env default
        legacy.rebind_origin_birth_generation = None;

        assert!(
            should_reap_abandoned_rebind_origin(&legacy, PAST_DEADLINE, CURRENT_GEN),
            "legacy row past mtime-age deadline must reap"
        );
        assert!(
            !should_reap_abandoned_rebind_origin(&legacy, WITHIN_DEADLINE, CURRENT_GEN),
            "legacy row within deadline must be preserved"
        );
    }

    // ----------------------------------------------------------------------
    // #3581 (codex TOCTOU fix): locked re-validate boundary for the periodic
    // placeholder-sweeper reap path. The sweeper passes an UNLOCKED snapshot to
    // `should_reap_abandoned_rebind_origin`; between that snapshot and the
    // delete, a normal intake / TUI claim can persist a brand-new live inflight
    // at the same sidecar path. `reap_abandoned_rebind_origin_locked_in_root`
    // must reload + re-validate identity + eligibility under the lock and skip
    // the unlink when the on-disk row is no longer the snapshotted orphan.
    // ----------------------------------------------------------------------

    #[test]
    fn locked_reap_skips_when_row_replaced_by_new_live_turn() {
        // (a) THE RACE: the sweeper snapshots an abandoned orphan, but before it
        // takes the lock a normal intake persists a brand-new LIVE turn at the
        // same channel path. The locked re-validate must DETECT the replacement
        // (live row no longer reapable) and skip the unlink so the new live turn
        // survives.
        let temp = TempDir::new().unwrap();
        let snapshot = reapable_rebind(3002, 4096, 1); // prior gen, reapable
        save_inflight_state_in_root(temp.path(), &snapshot).expect("save snapshot");
        assert!(should_reap_abandoned_rebind_origin(
            &snapshot,
            0,
            CURRENT_GEN
        ));

        // Simulate the racing intake: overwrite the same path with a live,
        // adopted, current-generation turn (NOT reapable). Same channel_id.
        let mut live = reapable_rebind(3002, 4096, CURRENT_GEN);
        live.rebind_origin = false; // a normal intake turn, not a rebind orphan
        live.turn_source = TurnSource::Managed;
        live.user_msg_id = 9999; // adopted → live-protected
        save_inflight_state_in_root(temp.path(), &live).expect("save live replacement");

        let outcome = reap_abandoned_rebind_origin_locked_in_root(
            temp.path(),
            &ProviderKind::Codex,
            &snapshot,
            CURRENT_GEN,
        );
        assert_eq!(
            outcome,
            RebindReapOutcome::Skipped,
            "a live replacement turn must NOT be reaped by a stale snapshot"
        );
        let after = saved_rows(temp.path(), &ProviderKind::Codex);
        assert_eq!(after.len(), 1, "the live replacement turn must survive");
        assert_eq!(after[0].user_msg_id, 9999, "survivor is the live turn");
        assert!(!after[0].rebind_origin);
    }

    // ----------------------------------------------------------------------
    // #3635: dead-watcher rebind-origin reap. A Watcher-owned rebind orphan
    // (the #897 birth shape) is invisible to `should_reap_abandoned_rebind_origin`
    // (its `== None` owner conjunct can never hold), so it leaked forever even
    // after the watcher died. `should_reap_dead_watcher_rebind_origin` reaps it
    // ONLY when a runtime-liveness probe proves the watcher dead. A LIVE watcher
    // (tmux pane up or recent runtime activity) is never reaped — the injected
    // `WatcherLiveness` oracle lets us pin both directions without real tmux.
    // ----------------------------------------------------------------------

    /// Test [`WatcherLiveness`] oracle: returns a fixed proven-dead verdict so a
    /// unit test can pin the alive vs proven-dead branch without spawning tmux or
    /// touching jsonl/.generation files.
    struct StubLiveness {
        proven_dead: bool,
    }
    impl WatcherLiveness for StubLiveness {
        fn is_proven_dead(&self, _state: &InflightTurnState) -> bool {
            self.proven_dead
        }
    }
    const DEAD: StubLiveness = StubLiveness { proven_dead: true };
    /// A Watcher-owned reapable rebind orphan: identical to `reapable_rebind`
    /// but with `relay_owner_kind = Watcher` (the #897 birth shape). This is the
    /// row the None-owner predicate can never touch.
    fn watcher_owned_rebind(
        channel_id: u64,
        last_offset: u64,
        birth_generation: u64,
    ) -> InflightTurnState {
        let mut state = reapable_rebind(channel_id, last_offset, birth_generation);
        state.set_relay_owner_kind(RelayOwnerKind::Watcher);
        // Sanity: the legacy None-owner predicate refuses this row outright.
        assert!(!should_reap_abandoned_rebind_origin(
            &state,
            PAST_DEADLINE,
            CURRENT_GEN
        ));
        state
    }

    #[test]
    fn idle_live_pane_rebind_reaped_at_deadline_3879() {
        // (a) #3879 REGRESSION GUARD — proven-dead/idle-stuck reaped at deadline.
        //
        // The live evidence: a watcher with a LIVE tmux pane (an idle TUI sitting
        // at `❯`) but NO recent runtime activity never adopted its empty
        // rebind-origin and was never reaped, leaving the placeholder LIVE for 64
        // min (32× the 120s deadline) and ABORTing every new TUI-direct turn.
        // The fixed `is_proven_dead` core now classifies `(Live, !activity)` as
        // proven dead, so the (correct) structural+deadline predicate finally
        // fires — but ONLY past the deadline (the re-adopt window stays open until
        // then).
        let proven_dead =
            proven_dead_from_signals(PaneLiveness::Live, /* activity_recent */ false);
        assert!(
            proven_dead,
            "#3879: an idle live-pane watcher (no recent activity) must be proven dead"
        );
        let oracle = StubLiveness { proven_dead };
        let state = watcher_owned_rebind(7201, 4096, CURRENT_GEN);
        assert!(
            should_reap_dead_watcher_rebind_origin(&state, PAST_DEADLINE, CURRENT_GEN, &oracle),
            "#3879: idle live-pane rebind-origin is reaped once past the deadline"
        );
        assert!(
            !should_reap_dead_watcher_rebind_origin(&state, WITHIN_DEADLINE, CURRENT_GEN, &oracle),
            "within the deadline the re-adopt window is still open — never reaped early"
        );
    }

    #[test]
    fn active_or_unknown_watcher_rebind_not_reaped_readopt_preserved_3879() {
        // (b) #3879 REGRESSION GUARD — re-adopt path preserved (#897/#3635).
        //
        // A watcher producing RECENT runtime activity (jsonl/.generation/rollout
        // writes) is genuinely working / re-adoptable and is NEVER proven dead,
        // so its rebind-origin survives even past the deadline — distinguishing
        // "temporarily quiet but re-adoptable" from "idle-stuck/dead".
        assert!(
            !proven_dead_from_signals(PaneLiveness::Live, /* activity_recent */ true),
            "live pane WITH recent activity = working/re-adoptable ⇒ preserved"
        );
        // A just-restarting watcher touches `.generation` before its pane
        // re-appears: DeadOrAbsent + recent activity must still preserve.
        assert!(
            !proven_dead_from_signals(PaneLiveness::DeadOrAbsent, /* activity_recent */ true),
            "restarting watcher (recent activity, pane not yet up) ⇒ preserved"
        );
        // An UNKNOWN probe (transient tmux hiccup) preserves regardless of activity.
        assert!(!proven_dead_from_signals(PaneLiveness::ProbeError, false));
        assert!(!proven_dead_from_signals(PaneLiveness::ProbeError, true));

        // End-to-end: the active-watcher verdict preserves the row past deadline.
        let oracle = StubLiveness {
            proven_dead: proven_dead_from_signals(
                PaneLiveness::Live,
                /* activity_recent */ true,
            ),
        };
        let state = watcher_owned_rebind(7202, 4096, CURRENT_GEN);
        assert!(
            !should_reap_dead_watcher_rebind_origin(&state, PAST_DEADLINE, CURRENT_GEN, &oracle),
            "active/re-adoptable watcher is NOT reaped — #897/#3635 re-adopt preserved"
        );
    }

    #[test]
    fn locked_dead_watcher_reap_unlinks_when_unlocked_probe_already_proved_dead() {
        // End-to-end through the locked re-validate helper after the unlocked
        // liveness probe already proved death: an unchanged Watcher orphan is
        // unlinked by the cheap fs-only locked checks.
        let temp = TempDir::new().unwrap();
        let orphan = watcher_owned_rebind(7101, 4096, 1); // prior gen → reap disjunct
        save_inflight_state_in_root(temp.path(), &orphan).expect("save");
        assert!(should_reap_dead_watcher_rebind_origin(
            &orphan,
            0,
            CURRENT_GEN,
            &DEAD
        ));

        let outcome = reap_dead_watcher_rebind_origin_locked_in_root(
            temp.path(),
            &ProviderKind::Codex,
            &orphan,
            CURRENT_GEN,
        );
        assert_eq!(outcome, RebindReapOutcome::Reaped);
        let after = saved_rows(temp.path(), &ProviderKind::Codex);
        assert!(after.is_empty(), "dead-watcher orphan must be gone");
    }

    #[test]
    fn locked_dead_watcher_reap_skips_when_runtime_activity_resumes() {
        // TOCTOU: the snapshot was proven-dead by the unlocked tmux probe, but
        // between that probe and the lock the watcher resumed writing runtime
        // files. The locked helper must observe that cheap fs-only activity
        // signal and skip the unlink without spawning tmux under the lock.
        let temp = crate::config::TestRuntimeRootGuard::new();

        let snapshot = watcher_owned_rebind(7102, 4096, 1); // prior gen, snapshot looked dead
        save_inflight_state_in_root(temp.path(), &snapshot).expect("save");
        let session = snapshot
            .tmux_session_name
            .as_deref()
            .expect("watcher-owned test row has a tmux session");
        let generation_path =
            crate::services::session_host::session_temp_path(session, "generation");
        if let Some(parent) = std::path::Path::new(&generation_path).parent() {
            std::fs::create_dir_all(parent).expect("create runtime sessions dir");
        }
        std::fs::write(&generation_path, "resumed").expect("touch generation marker");

        let outcome = reap_dead_watcher_rebind_origin_locked_in_root(
            temp.path(),
            &ProviderKind::Codex,
            &snapshot,
            CURRENT_GEN,
        );
        assert_eq!(
            outcome,
            RebindReapOutcome::Skipped,
            "a watcher that resumed runtime writes mid-sweep must NOT be reaped"
        );
        let after = saved_rows(temp.path(), &ProviderKind::Codex);
        assert_eq!(after.len(), 1, "the resumed watcher's row must survive");
        assert!(after[0].rebind_origin);
    }
}

#[cfg(test)]
mod recovery_relay_attempts_tests {
    use super::{InflightTurnState, inflight_state_path, save_inflight_state_in_root, saved_rows};
    use crate::services::provider::ProviderKind;
    use tempfile::TempDir;

    fn make_state(channel_id: u64) -> InflightTurnState {
        InflightTurnState::new(
            ProviderKind::Codex,
            channel_id,
            Some("adk-cdx".to_string()),
            7,
            42,
            43,
            "hello".to_string(),
            Some("session-3293".to_string()),
            Some(format!("AgentDesk-codex-adk-cdx-{channel_id}")),
            Some("/tmp/out.jsonl".to_string()),
            Some("/tmp/in.fifo".to_string()),
            0,
        )
    }

    #[test]
    fn finalizer_turn_id_uses_injected_prompt_and_round_trips() {
        let temp = crate::config::TestRuntimeRootGuard::new();
        let mut state = make_state(932_932);
        state.user_msg_id = 0;
        state.current_msg_id = 0;
        state.injected_prompt_message_id = Some(555_777);
        save_inflight_state_in_root(temp.path(), &state).expect("save");

        let loaded = saved_rows(temp.path(), &ProviderKind::Codex);
        assert_eq!(loaded[0].finalizer_turn_id, 555_777);

        let reloaded = saved_rows(temp.path(), &ProviderKind::Codex);
        assert_eq!(reloaded[0].finalizer_turn_id, loaded[0].finalizer_turn_id);
    }

    #[test]
    fn missing_finalizer_turn_id_is_backfilled_and_restart_stable() {
        let _runtime = crate::config::TestRuntimeRootGuard::new();
        let root = super::inflight_runtime_root().unwrap();
        let mut state = make_state(932_933);
        state.user_msg_id = 0;
        state.current_msg_id = 0;
        state.injected_prompt_message_id = None;
        let path = inflight_state_path(&root, &ProviderKind::Codex, state.channel_id);
        save_inflight_state_in_root(&root, &state).expect("save");
        let mut raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        raw.as_object_mut().unwrap().remove("finalizer_turn_id");
        std::fs::write(&path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();

        let loaded = super::load_inflight_state(&ProviderKind::Codex, state.channel_id).unwrap();
        assert_ne!(loaded.finalizer_turn_id, 0);
        let reloaded = super::load_inflight_state(&ProviderKind::Codex, state.channel_id).unwrap();
        assert_eq!(reloaded.finalizer_turn_id, loaded.finalizer_turn_id);
    }

    #[test]
    fn guarded_clear_accepts_finalizer_turn_id_for_zero_user_msg_id() {
        let temp = TempDir::new().unwrap();
        let mut state = make_state(932_934);
        state.user_msg_id = 0;
        state.current_msg_id = 0;
        state.finalizer_turn_id = 812_934;
        save_inflight_state_in_root(temp.path(), &state).expect("save");

        let outcome = super::clear_inflight_state_if_matches_in_root(
            temp.path(),
            &ProviderKind::Codex,
            state.channel_id,
            state.finalizer_turn_id,
        );
        assert_eq!(outcome, super::GuardedClearOutcome::Cleared);
    }
}

#[cfg(all(test, unix))]
#[path = "inflight/native_stop_busy_tests.rs"]
mod native_stop_busy_tests;

#[cfg(test)]
#[path = "inflight/o_seed_observation_tests.rs"]
mod o_seed_observation_tests;
