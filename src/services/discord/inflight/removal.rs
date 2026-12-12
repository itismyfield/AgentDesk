//! Inflight removal, stale-generation invalidation, and the non-destructive loader.

use super::store;
use super::store::InflightStateFileLock;
use super::*;
use std::collections::HashMap;
use std::path::Path;
#[cfg(test)]
mod restart_marker_lifetime_tests;
mod restore_failure;
use restore_failure::RestoreFailure;

fn channel_id_from_path(path: &Path) -> u64 {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .and_then(|stem| stem.parse::<u64>().ok())
        .unwrap_or(0)
}

fn user_msg_id_for_inflight_remove_log(path: &Path) -> u64 {
    fs::read_to_string(path)
        .ok()
        .and_then(|content| parse_inflight_state_content(&content).ok())
        .map(|state| state.user_msg_id)
        .unwrap_or(0)
}

pub(crate) fn log_inflight_remove(
    provider: &ProviderKind,
    channel_id: u64,
    user_msg_id: u64,
    reason: &'static str,
    path: &Path,
) {
    tracing::warn!(
        target: "agentdesk::inflight_remove",
        provider = %provider.as_str(),
        channel_id,
        user_msg_id,
        reason,
        path = %path.display(),
        "discord inflight state row removal"
    );
}

fn log_loader_inflight_remove(
    provider: &ProviderKind,
    channel_id: u64,
    user_msg_id: u64,
    reason: &'static str,
    path: &Path,
    state: Option<&InflightTurnState>,
    current_generation: u64,
) {
    let born_generation = state.map(|row| row.born_generation);
    let tmux_session_name_present = state.is_some_and(|row| row.tmux_session_name.is_some());
    let age_secs = inflight_age_secs_for_path(path);
    tracing::warn!(
        target: "agentdesk::inflight_remove",
        provider = %provider.as_str(),
        channel_id,
        user_msg_id,
        reason,
        path = %path.display(),
        born_generation = ?born_generation,
        current_generation,
        tmux_session_name_present,
        age_secs = ?age_secs,
        "discord inflight state row removal"
    );
}

fn loader_gate_refuses(state: &InflightTurnState, current_generation: u64) -> bool {
    row_is_current_generation(state, current_generation) && state.tmux_session_name.is_some()
}

fn loader_gate_refuses_with_allocation(
    state: &InflightTurnState,
    allocation: crate::services::discord::runtime_store::ProcessGenerationAllocation,
) -> bool {
    loader_gate_refuses(state, allocation.generation)
}

/// §7.2-1's refusal payload for the loader fence, filed under an invariant name
/// it SHARES with `clear_store::reconcile_gate::refusal_details`.
///
/// The two producers publish DIFFERENT field sets under that one name (#5462 S5
/// r3). Here `user_msg_id` / `finalizer_turn_id` / `turn_nonce` / `updated_at` /
/// `save_generation` / `tmux_session_name` are unprefixed because they come off
/// the row this fence just read under the lock. The reconcile site builds those
/// same six from a caller snapshot that is already stale by the time its fence
/// judges, so #5462 S5 r2 gave them a `snapshot_` prefix rather than let them
/// stand in for the row it protected. Unifying the schemas is not the fix —
/// each spelling is true where it stands — so `site` is the discriminator: the
/// `load_inflight_states_from_root_stale` written below, against the reconcile
/// site's `clear_*_for_reconcile`. A §9-2-style query filtering an unprefixed
/// field (`details->>'tmux_session_name' IS NOT NULL`) therefore counts this
/// site only, and drops every reconcile-gate row without saying so.
fn record_loader_generation_gate(
    state: &InflightTurnState,
    allocation: crate::services::discord::runtime_store::ProcessGenerationAllocation,
    path: &Path,
) {
    record_inflight_invariant_with_severity(
        false,
        state,
        "reconcile_never_clears_current_generation_row",
        "src/services/discord/inflight/removal.rs:load_inflight_states_from_root",
        "destructive inflight loader must preserve a named row matching the process generation",
        serde_json::json!({
            "site": "load_inflight_states_from_root_stale",
            "born_generation": state.born_generation,
            "current_generation": allocation.generation,
            "epoch_route": allocation.epoch_route(),
            "epoch_advanced": allocation.epoch_advanced(),
            "user_msg_id": state.user_msg_id,
            "finalizer_turn_id": state.finalizer_turn_id,
            "turn_nonce": state.turn_nonce,
            "updated_at": state.updated_at,
            "save_generation": state.save_generation,
            "tmux_session_name": state.tmux_session_name,
            "path": path.display().to_string(),
        }),
        ObsSeverity::Warn,
    );
}

/// Lifecycle kind for the loader fence's allow counter (#5462 S5 r2).
///
/// Deliberately NOT `reconcile_generation_gate_allowed`: that kind belongs to
/// `clear_store/reconcile_gate.rs`, where "allowed" means the fence delegated
/// and the identity guard behind it may still refuse, and where the payload
/// carries `generation_relation` / `current_generation_nonzero` /
/// `delegated_outcome`. Here "allowed" means the row is unlinked immediately and
/// none of those three fields exist. Sharing one kind put two incompatible
/// schemas and two meanings of "allowed" behind a single name, so
/// `delegated_outcome = "Cleared"` — the natural filter for "the gate let a real
/// destruction through" — silently dropped every loader row.
const LOADER_GENERATION_GATE_ALLOWED: &str = "loader_generation_gate_allowed";

/// #5462 S5 §7.2-2 for the loader fence. Its refusal above is an invariant WARN,
/// so without this the analysis stream counts blocked removals but not permitted
/// ones — and a reject count with no allow count cannot tell an over-blocking
/// fence from a quiet boot. §7.1: `emit_inflight_lifecycle_event` never reaches
/// stdout, so §7.2-2's `tracing::info!` half is what makes the allow side
/// visible in a release log at all.
///
/// The generation/name triple is raw rather than bucketed because §9-2's transfer
/// condition is one combination this fence deliberately does NOT refuse (current
/// generation, no tmux name), which becomes a filter over these fields. §7.2-6's
/// removal log (`log_loader_inflight_remove`) carries the same triple by NAME,
/// but not in the same representation: it renders `born_generation` as
/// `Some(N)`/`None` rather than a number, and adds `age_secs` that the allow
/// side has no equivalent for. The tmux item is NOT one of the differences —
/// the removal log derives the same bool under the same
/// `tmux_session_name_present` spelling (#5462 S5 r3 correction). The site that
/// publishes the raw string `tmux_session_name` is the loader's REFUSAL WARN,
/// `record_loader_generation_gate` above, which is the stream this event is
/// actually the counterpart of.
///
/// A fourth difference runs the other way, so "the same triple by NAME" does not
/// cover it: `current_generation_row`, the derived fence bool below, exists on
/// the allow event alone — neither the removal log nor the refusal WARN carries
/// it, and both would have to recompute it from their generation pair. Joining
/// any two of these streams needs those normalizations first.
///
/// One more asymmetry, this time in the reconcile allow event rather than here
/// (#5462 S5 r4): its `born_generation` and `generation_relation` are spelled
/// WITHOUT the `snapshot_` prefix that its own refusal payload gives stale
/// caller fields, yet both are derived from that caller snapshot and not from a
/// locked re-read — only its `current_generation_nonzero` comes from the epoch.
/// Every generation field on THIS event instead comes off the row this fence
/// just read under its own lock. That site also counts rows this one never
/// could: its `Delegated(GuardedClearOutcome::Missing)` arm stamps a bucket even
/// when the state file could not be read or could not be parsed, so the row it
/// classifies may no longer be on disk at all.
fn emit_loader_generation_gate_allowed(
    provider: &ProviderKind,
    state: &InflightTurnState,
    allocation: crate::services::discord::runtime_store::ProcessGenerationAllocation,
    path: &Path,
) {
    let current_generation_row = row_is_current_generation(state, allocation.generation);
    let epoch_route = allocation.epoch_route();
    let epoch_advanced = allocation.epoch_advanced();
    let tmux_session_name_present = state.tmux_session_name.is_some();
    crate::services::observability::emit_inflight_lifecycle_event(
        provider.as_str(),
        state.channel_id,
        state.dispatch_id.as_deref(),
        state.session_key.as_deref(),
        None,
        LOADER_GENERATION_GATE_ALLOWED,
        serde_json::json!({
            "site": "load_inflight_states_from_root_stale",
            "born_generation": state.born_generation,
            "current_generation": allocation.generation,
            "epoch_route": epoch_route,
            "epoch_advanced": epoch_advanced,
            "current_generation_row": current_generation_row,
            "tmux_session_name_present": tmux_session_name_present,
            "user_msg_id": state.user_msg_id,
            "path": path.display().to_string(),
        }),
    );
    tracing::info!(
        provider = %provider.as_str(),
        channel_id = state.channel_id,
        user_msg_id = state.user_msg_id,
        born_generation = state.born_generation,
        current_generation = allocation.generation,
        epoch_route,
        epoch_advanced,
        current_generation_row,
        tmux_session_name_present,
        site = "load_inflight_states_from_root_stale",
        path = %path.display(),
        "loader generation gate allowed destructive inflight row removal"
    );
}

pub(crate) fn log_inflight_remove_for_path(
    provider: &ProviderKind,
    channel_id: u64,
    reason: &'static str,
    path: &Path,
) {
    log_inflight_remove(
        provider,
        channel_id,
        user_msg_id_for_inflight_remove_log(path),
        reason,
        path,
    );
}

/// #2437 (#2427 C wire) boot-time bulk invalidate. Removes inflight
/// state files whose `restart_generation` does not match
/// `current_generation` AND that are NOT planned-restart rows. The
/// planned-restart gate in `stale_removal_reason` (this file, the
/// `state.restart_mode.is_some()` branch) already handles its own
/// generation-mismatch eviction with `DRAIN_RESTART_MAX_AGE_SECS` /
/// `HOT_SWAP_HANDOFF_MAX_AGE_SECS` retention — do not double-evict
/// those here or recovery will lose handoff rows from the prior
/// generation.
///
/// Skips:
///   * `state.restart_mode.is_some()` — planned restart / hot-swap.
///   * `state.rebind_origin` — rebind API owns these, not generation.
///   * `state.restart_generation == Some(current_generation)` — this
///     generation's own rows.
///
/// Returns the number of state files removed. Intended to be called
/// **once per provider** at dcserver boot, BEFORE
/// `restore_inflight_turns`, so recovery does not revive a row from a
/// generation whose tmux session no longer exists.
pub fn invalidate_stale_generation(provider: &ProviderKind, current_generation: u64) -> usize {
    let Some(root) = inflight_runtime_root() else {
        return 0;
    };
    let removed = invalidate_stale_generation_in_root(&root, provider, current_generation);
    removed.len()
}

/// Test-friendly variant. Returns the list of evicted `(channel_id,
/// row_generation)` tuples so unit tests can pin both the count and
/// the row identities without re-loading the directory.
pub(super) fn invalidate_stale_generation_in_root(
    root: &Path,
    provider: &ProviderKind,
    current_generation: u64,
) -> Vec<(u64, Option<u64>)> {
    let states = load_inflight_states_from_root_excluding(root, provider, |_| false);
    let mut removed = Vec::new();
    for state in states {
        if state.restart_mode.is_some() {
            continue;
        }
        if state.rebind_origin {
            // #3581: a rebind-origin row is normally owned by the rebind API
            // and skipped here. The one exception is an abandoned, never-
            // progressed orphan from a STALL-WATCHDOG respawn: reap it at boot
            // if it is past its deadline OR was born in a prior generation.
            // The reap predicate's strict conjunction guarantees a live /
            // adopted rebind is never touched.
            //
            // #3581 (codex TOCTOU fix): gate the unlocked-snapshot pre-check
            // with the same locked re-validate-then-unlink helper the periodic
            // sweeper now uses, so boot and sweeper stay consistent and a row
            // replaced between the snapshot and the lock is never wiped.
            let path = inflight_state_path(root, provider, state.channel_id);
            let age_secs = rebind_origin_age_secs(&path, &state);
            if should_reap_abandoned_rebind_origin(&state, age_secs, current_generation)
                && reap_abandoned_rebind_origin_locked_in_root(
                    root,
                    provider,
                    &state,
                    current_generation,
                ) == RebindReapOutcome::Reaped
            {
                emit_reap_abandoned_rebind_origin(
                    provider,
                    &state,
                    age_secs,
                    current_generation,
                    "invalidate_stale_generation_boot",
                );
                removed.push((state.channel_id, state.rebind_origin_birth_generation));
            }
            continue;
        }
        // Codex review HIGH on PR #2460: normal rows are constructed with
        // `restart_generation: None` (see `InflightTurnState::new`). The
        // previous `Some(current_generation)` guard alone would evict every
        // healthy current-generation row at boot. Preserve unstamped rows
        // too so only rows explicitly stamped from a PRIOR generation are
        // evicted. (Stale unstamped rows are still bounded by the
        // intake-time staleness threshold path; this function is the
        // boot-time hammer, not the long-lived cleaner.)
        match state.restart_generation {
            None => continue,
            Some(row_generation) if row_generation == current_generation => continue,
            Some(_) => {}
        }
        let path = inflight_state_path(root, provider, state.channel_id);
        let Ok(_lock) = lock_inflight_state_path(&path) else {
            continue;
        };
        let Some(state) = read_inflight_state_content(&path) else {
            continue;
        };
        if state.provider_kind().as_ref() != Some(provider) {
            continue;
        }
        if receipt_protected_path(&path) {
            continue;
        }
        if state.restart_mode.is_some() {
            continue;
        }
        if state.rebind_origin {
            continue;
        }
        match state.restart_generation {
            None => continue,
            Some(row_generation) if row_generation == current_generation => continue,
            Some(_) => {}
        }
        // An execution that consumed an origin ends here as failed; boot records that receipt.
        if state.terminal_receipt.is_some()
            || boot_reaper::recorded_recovery::keeps(root, provider, &state)
            || super::terminal_receipt_stamp::keep_owed_row_marked(&path, &state).is_some()
        {
            continue;
        }
        log_inflight_remove(
            provider,
            state.channel_id,
            state.user_msg_id,
            "invalidate_stale_generation_boot",
            &path,
        );
        if crate::services::discord::inflight::row_removed::unlink(&path, || fs::remove_file(&path))
            .is_ok()
        {
            // Only emit observability when called via the env wrapper —
            // raw `_in_root` calls are unit tests and we want to keep
            // them deterministic.
            crate::services::observability::emit_inflight_lifecycle_event(
                provider.as_str(),
                state.channel_id,
                state.dispatch_id.as_deref(),
                None,
                None,
                "evict_stale_generation",
                serde_json::json!({
                    "reason": "generation_mismatch_boot",
                    "row_generation": state.restart_generation,
                    "current_generation": current_generation,
                    "user_msg_id": state.user_msg_id,
                }),
            );
            removed.push((state.channel_id, state.restart_generation));
        }
    }
    removed
}

fn planned_restart_retention_secs(restart_mode: InflightRestartMode) -> u64 {
    match restart_mode {
        InflightRestartMode::DrainRestart => DRAIN_RESTART_MAX_AGE_SECS,
        InflightRestartMode::HotSwapHandoff => HOT_SWAP_HANDOFF_MAX_AGE_SECS,
    }
}

#[cfg(any(test, feature = "test-support"))]
pub use super::stale_read_test_support::set_test_tmux_alive_override;

/// A stale row is kept unless tmux confirms its pane dead; another host keeps it too.
fn tmux_pane_alive_for_stale_check(name: &str, state: &InflightTurnState) -> bool {
    use crate::services::discord::host_liveness;
    if !host_liveness::local_tmux(name, Some(state)) {
        return true;
    }
    #[cfg(any(test, feature = "test-support"))]
    if let Some(alive) = super::stale_read_test_support::pane_alive_override(name) {
        return alive;
    }
    host_liveness::not_dead(host_liveness::observe_liveness(name, Some(state)))
}

pub(super) fn stale_removal_reason(
    state: &InflightTurnState,
    age_secs: u64,
    current_generation: u64,
) -> Option<String> {
    if state.herdr_before_start_stop.is_some() {
        return None;
    }
    // A marked row is removed only after boot or the next admission records its receipt.
    if state.terminal_receipt.is_some() {
        return None;
    }
    match state.restart_mode {
        Some(restart_mode) => {
            // A planned-restart row is intentionally authored by the outgoing
            // process and consumed by its immediate replacement. Therefore an
            // E -> E+1 generation mismatch is the normal handoff shape, not stale
            // evidence. Retention and the live-pane override below bound orphaned
            // markers; successful recovery adoption clears the restart marker.
            let replacement_handoff = state.restart_generation.is_some_and(|generation| {
                generation == current_generation
                    || generation.saturating_add(1) == current_generation
            });
            if !replacement_handoff {
                return Some(format!(
                    "removing {} inflight state outside replacement generation window {:?} (current generation {})",
                    restart_mode.label(),
                    state.restart_generation,
                    current_generation
                ));
            }
            let max_age = planned_restart_retention_secs(restart_mode);
            if age_secs > max_age {
                // Defense-in-depth: when DrainRestart inflight ages past the
                // 30-min retention window, refuse to wipe if the inflight's
                // tmux pane is still alive. Wiping the row strands the live
                // CLI's eventual response — see the 2026-05-26 incident where
                // repeated quick-exits left a codex turn pane alive but its
                // inflight anchor was removed at the 10th boot. Only one
                // probe per stale row, gated by all the cheaper checks above.
                if matches!(restart_mode, InflightRestartMode::DrainRestart)
                    && let Some(name) = state.tmux_session_name.as_deref()
                    && tmux_pane_alive_for_stale_check(name, state)
                {
                    tracing::info!(
                        "  ⚠ inflight stale-age ({age_secs}s > {max_age}s) overridden — session '{name}' not confirmed dead (channel {})",
                        state.channel_id
                    );
                    return None;
                }
                return Some(format!(
                    "removing stale {} inflight state file ({age_secs}s old > {max_age}s)",
                    restart_mode.label()
                ));
            }
            None
        }
        None => {
            if age_secs > INFLIGHT_MAX_AGE_SECS {
                if let Some(name) = state.tmux_session_name.as_deref()
                    && tmux_pane_alive_for_stale_check(name, state)
                {
                    tracing::info!(
                        "  ⚠ inflight stale-age ({age_secs}s > {INFLIGHT_MAX_AGE_SECS}s) overridden — session '{name}' not confirmed dead (channel {})",
                        state.channel_id
                    );
                    return None;
                }
                Some(format!(
                    "removing stale inflight state file ({age_secs}s old > {INFLIGHT_MAX_AGE_SECS}s)"
                ))
            } else {
                None
            }
        }
    }
}

fn stale_removal_reason_for_path(
    path: &Path,
    state: &InflightTurnState,
    current_generation: u64,
) -> Option<String> {
    stale_removal_reason(state, inflight_age_secs_for_path(path)?, current_generation)
}

/// One row's loader verdict. Deciding never writes: every hide verdict and
/// the gate refusal carry the sidecar lock they were decided under, so the boot
/// reaper acts on them without releasing that lock first.
enum RowVerdict {
    /// Returned; the flag marks an unlocked parse that needs a finalizer-id backfill.
    Keep(InflightTurnState, bool),
    /// Returned without backfill: stale, but the generation gate refuses.
    KeepGateRefused(InflightTurnState, InflightStateFileLock),
    /// Hidden stale row: reason, unlocked snapshot, locked re-read.
    HideStale(
        String,
        InflightTurnState,
        InflightTurnState,
        InflightStateFileLock,
    ),
    /// Hidden foreign row: log label, unlocked snapshot, locked re-read.
    HideForeign(
        &'static str,
        InflightTurnState,
        InflightTurnState,
        InflightStateFileLock,
    ),
    /// Hidden unparseable row: unlocked bytes, locked bytes.
    HideMalformed(String, String, InflightStateFileLock),
    /// Nothing to return; `true` when the scan is left incomplete.
    Skip(bool),
}

/// Takes the row's lock and re-reads it; anything but a parsed row is already
/// the verdict.
fn relock(
    path: &Path,
    content: &str,
) -> Result<(InflightTurnState, InflightStateFileLock), Box<RowVerdict>> {
    let lock = lock_inflight_state_path(path).map_err(|_| Box::new(RowVerdict::Skip(true)))?;
    match fs::read_to_string(path) {
        Ok(locked) => match parse_inflight_state_content(&locked) {
            Ok(state) if state.herdr_before_start_stop.is_some() => {
                Err(Box::new(RowVerdict::Keep(state, false)))
            }
            Ok(state) => Ok((state, lock)),
            Err(_) if raw_before_start_receipt(&locked) => Err(Box::new(RowVerdict::Skip(true))),
            Err(_) => Err(Box::new(RowVerdict::HideMalformed(
                content.to_string(),
                locked,
                lock,
            ))),
        },
        Err(error) => Err(Box::new(RowVerdict::Skip(
            error.kind() != std::io::ErrorKind::NotFound,
        ))),
    }
}

/// One channel's row as the probe scan shows it, without the finalizer backfill a scan writes
/// into every row it reads; `Err` when the root or the row cannot be read or parsed.
pub fn load_channel_inflight_for_probe(
    provider: &ProviderKind,
    channel_id: u64,
) -> Result<Option<InflightTurnState>, String> {
    let root = super::inflight_runtime_root().ok_or("inflight root unavailable")?;
    let path = super::inflight_state_path(&root, provider, channel_id);
    match fs::metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
        Ok(_) => {}
    }
    let allocation = crate::services::discord::runtime_store::process_generation_binding();
    match classify_inflight_row(&path, provider, allocation) {
        RowVerdict::Keep(state, _) | RowVerdict::KeepGateRefused(state, _) => Ok(Some(state)),
        RowVerdict::Skip(true) => Err(format!("inflight row unreadable: {}", path.display())),
        RowVerdict::HideMalformed(..) => {
            Err(format!("inflight row unparseable: {}", path.display()))
        }
        RowVerdict::Skip(false) | RowVerdict::HideStale(..) | RowVerdict::HideForeign(..) => {
            Ok(None)
        }
    }
}

fn classify_inflight_row(
    path: &Path,
    provider: &ProviderKind,
    allocation: crate::services::discord::runtime_store::ProcessGenerationAllocation,
) -> RowVerdict {
    classify_inflight_row_for_restore(path, provider, allocation, false)
}

fn classify_inflight_row_for_restore(
    path: &Path,
    provider: &ProviderKind,
    allocation: crate::services::discord::runtime_store::ProcessGenerationAllocation,
    retain_for_restore: bool,
) -> RowVerdict {
    let generation = allocation.generation;
    let verdict = || -> Result<RowVerdict, Box<RowVerdict>> {
        let Ok(content) = fs::read_to_string(path) else {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] ⚠ failed to read inflight state file: {}",
                path.display()
            );
            return Ok(RowVerdict::Skip(true));
        };
        let (mut state, mut backfill) =
            match parse_inflight_state_content_with_finalizer_backfill(&content) {
                Ok(parsed) => parsed,
                Err(_) => (relock(path, &content)?.0, false),
            };
        if raw_before_start_receipt(&content) {
            return Ok(RowVerdict::Keep(state, false));
        }
        let foreign = |row: &InflightTurnState| row.provider_kind().as_ref() != Some(provider);
        if foreign(&state) {
            let (locked, lock) = relock(path, &content)?;
            if foreign(&locked) {
                let label = "load_inflight_states_from_root_provider_mismatch";
                return Ok(RowVerdict::HideForeign(label, state, locked, lock));
            }
            (state, backfill) = (locked, false);
        }
        let retain = retain_for_restore && state.restart_mode.is_none();
        if retain || stale_removal_reason_for_path(path, &state, generation).is_none() {
            return Ok(RowVerdict::Keep(state, backfill));
        }
        let (locked, lock) = relock(path, &content)?;
        if foreign(&locked) {
            let label = "load_inflight_states_from_root_stale_provider_mismatch";
            return Ok(RowVerdict::HideForeign(label, state, locked, lock));
        }
        Ok(
            match stale_removal_reason_for_path(path, &locked, generation) {
                Some(_)
                    if !retain_for_restore
                        && loader_gate_refuses_with_allocation(&locked, allocation) =>
                {
                    RowVerdict::KeepGateRefused(locked, lock)
                }
                Some(reason) => {
                    match boot_reaper::recorded_recovery::mark_owed(path, provider, &locked) {
                        Some(marked) => RowVerdict::Keep(marked, false),
                        None => RowVerdict::HideStale(reason, state, locked, lock),
                    }
                }
                None => RowVerdict::Keep(locked, false),
            },
        )
    };
    verdict().unwrap_or_else(|verdict| *verdict)
}

pub struct InflightProbeLoad {
    pub states: Vec<InflightTurnState>,
    pub complete: bool,
}

#[cfg(any(test, feature = "test-support"))]
pub fn load_inflight_probe_scoped(provider: &ProviderKind, channel: u64) -> InflightProbeLoad {
    let Some(root) = inflight_runtime_root() else {
        return InflightProbeLoad {
            states: Vec::new(),
            complete: false,
        };
    };
    if channel == 0 {
        return InflightProbeLoad {
            states: Vec::new(),
            complete: false,
        };
    }
    load_inflight_probe_with_scope(&root, provider, |id| id != channel, Some(channel))
}

mod scoped_restore;
#[cfg(any(test, feature = "test-support"))]
pub use scoped_restore::invalidate_stale_generation_scoped;

pub(super) fn load_inflight_states_from_root(
    root: &Path,
    provider: &ProviderKind,
) -> Vec<InflightTurnState> {
    load_inflight_states_for_probe_from_root(root, provider).states
}

pub(super) fn load_inflight_states_from_root_excluding(
    root: &Path,
    provider: &ProviderKind,
    exclude_channel: impl Fn(u64) -> bool,
) -> Vec<InflightTurnState> {
    load_inflight_probe_from_root_excluding(root, provider, exclude_channel).states
}

/// The excluding scan with its completeness, for callers that must not read a short scan as empty.
pub(super) fn load_inflight_probe_from_root_excluding(
    root: &Path,
    provider: &ProviderKind,
    exclude_channel: impl Fn(u64) -> bool,
) -> InflightProbeLoad {
    load_inflight_states_for_probe_from_root_excluding(root, provider, exclude_channel)
}

/// Rows the loader's verdict would retire are hidden, never unlinked or
/// renamed: `boot_reaper` is their only retirement path.
pub fn load_inflight_states_for_probe_from_root(
    root: &Path,
    provider: &ProviderKind,
) -> InflightProbeLoad {
    load_inflight_states_for_probe_from_root_excluding(root, provider, |_| false)
}

fn load_inflight_states_for_probe_from_root_excluding(
    root: &Path,
    provider: &ProviderKind,
    exclude_channel: impl Fn(u64) -> bool,
) -> InflightProbeLoad {
    load_inflight_probe_with_scope(root, provider, exclude_channel, None)
}

use scoped_restore::backfill_scoped_restore;

fn load_inflight_probe_with_scope(
    root: &Path,
    provider: &ProviderKind,
    exclude_channel: impl Fn(u64) -> bool,
    scope: Option<u64>,
) -> InflightProbeLoad {
    let dir = inflight_provider_dir(root, provider);
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            return InflightProbeLoad {
                states: Vec::new(),
                complete: error.kind() == std::io::ErrorKind::NotFound,
            };
        }
    };
    let mut states = Vec::new();
    let mut complete = true;
    let mut tmux_owners: HashMap<String, u64> = HashMap::new();
    let allocation = crate::services::discord::runtime_store::process_generation_binding();
    for entry in entries {
        let path = match entry {
            Ok(entry) => entry.path(),
            Err(_) => {
                complete = false;
                continue;
            }
        };
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if scope.is_some_and(|channel| channel_id_from_path(&path) != channel) {
            continue;
        }
        // Exclude by canonical filename before classification can lock or backfill an old row.
        if let Some(channel) = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(|stem| stem.parse::<u64>().ok())
            && exclude_channel(channel)
        {
            continue;
        }
        let verdict = if scope.is_some() {
            classify_inflight_row_for_restore(&path, provider, allocation, true)
        } else {
            classify_inflight_row(&path, provider, allocation)
        };
        let state = match verdict {
            RowVerdict::Keep(state, true) => {
                let backfilled = if scope.is_some() {
                    backfill_scoped_restore(root, &path, provider)
                } else {
                    backfill_finalizer_turn_id_under_lock(root, &path, provider).ok_or_else(|| {
                        RestoreFailure::Rejected("legacy backfill incomplete".into())
                    })
                };
                complete &= backfilled.is_ok();
                backfilled.unwrap_or(state)
            }
            RowVerdict::Keep(state, false) | RowVerdict::KeepGateRefused(state, _) => state,
            RowVerdict::Skip(incomplete) => {
                complete &= !incomplete;
                continue;
            }
            RowVerdict::HideStale(..)
            | RowVerdict::HideForeign(..)
            | RowVerdict::HideMalformed(..) => {
                complete &= scope.is_none();
                continue;
            }
        };
        if scope.is_some_and(|channel| state.channel_id != channel) {
            complete = false;
            continue;
        }
        if let Some(tmux_session_name) = state
            .tmux_session_name
            .as_deref()
            .filter(|value| !value.trim().is_empty())
        {
            if let Some(previous_channel_id) =
                tmux_owners.insert(tmux_session_name.to_string(), state.channel_id)
            {
                record_inflight_invariant(
                    false,
                    &state,
                    "inflight_tmux_one_to_one",
                    "src/services/discord/inflight.rs:load_inflight_states_from_root",
                    "one tmux session must not be owned by multiple inflight channel files",
                    serde_json::json!({
                        "tmux_session_name": tmux_session_name,
                        "previous_channel_id": previous_channel_id,
                        "current_channel_id": state.channel_id,
                        "path": path.display().to_string(),
                    }),
                );
            }
        }
        states.push(state);
    }
    InflightProbeLoad { states, complete }
}

pub mod boot_custody;
use boot_custody::inflight_age_secs_for_path;
pub use boot_custody::inflight_runtime_root;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub(in crate::services::discord) use boot_custody::persist_native_boot_record;
#[cfg(unix)]
pub(in crate::services::discord) use boot_custody::{
    native_boot_records_held, persist_native_boot_record_off_worker, preserve_native_before_discard,
};
pub(in crate::services::discord) mod boot_reaper;
pub mod custody_notice;
pub use boot_reaper::reap_inflight_rows_at_boot_blocking;
pub use boot_reaper::recorded_recovery::{
    discover_before_reap, journal_completed, journal_work, recorded_journals, refresh_journals,
};
#[cfg(any(test, feature = "test-support"))]
pub use custody_notice::custody_notice_text;
pub use custody_notice::fence_custody_notice;
#[cfg(test)]
mod boot_custody_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod custody_notice_test_support;
#[cfg(test)]
mod custody_notice_tests;
#[cfg(test)]
mod input_fence_reaper_tests;
#[cfg(test)]
pub(super) mod nondestructive_loader_tests {
    use super::boot_reaper::{BootReapOnce, BootReapReport, reap_inflight_rows_at_boot_in_root};
    use super::*;

    #[cfg(unix)]
    pub(in crate::services::discord::inflight) fn reap_orphan_sidecars(
        root: &Path,
        provider: &ProviderKind,
    ) -> usize {
        reap_inflight_rows_at_boot_in_root(root, provider).reaped_orphan_sidecars
    }

    pub(super) use super::super::stale_read_test_support::{CLAUDE, Env, G, STALE, row};
    use super::super::stale_read_test_support::{seed_retirable, snapshot};

    impl Env {
        fn reap(&self) -> BootReapReport {
            reap_inflight_rows_at_boot_in_root(&self.dir(), &CLAUDE)
        }
    }

    // The archive-defer probe of one thread saves no other thread's row, even one a full scan
    // would backfill; an unreadable row of the probed thread defers it.
    #[tokio::test(flavor = "current_thread")]
    async fn archive_defer_probe_reads_only_the_probed_thread() {
        let env = Env::new();
        crate::services::discord::install_engine_probes();
        let mut other = row(5_996_101, Some("AgentDesk-claude-p4r-b"));
        other.born_generation = G;
        let other = env.seed(&other, 0);
        let mut raw: serde_json::Value =
            serde_json::from_slice(&fs::read(&other).unwrap()).unwrap();
        raw.as_object_mut().unwrap().remove("finalizer_turn_id");
        fs::write(&other, raw.to_string()).unwrap();
        let before = snapshot(&other);
        let defer = crate::services::discord::should_defer_thread_archive_pg;
        assert_eq!(defer(None, "5996100").await, Ok(false));
        assert_eq!(
            snapshot(&other),
            before,
            "another thread's row is not saved"
        );
        assert_eq!(defer(None, "5996101").await, Ok(true), "a fresh row defers");
        assert_eq!(
            snapshot(&other),
            before,
            "nor is the probed thread's own row"
        );
        let unreadable = inflight_state_path(&env.dir(), &CLAUDE, 5_996_102);
        fs::create_dir_all(unreadable).unwrap();
        assert_eq!(
            defer(None, "5996102").await,
            Ok(true),
            "an unreadable row defers"
        );
        let malformed = inflight_state_path(&env.dir(), &CLAUDE, 5_996_103);
        fs::write(&malformed, "{ malformed json ]").unwrap();
        let before = snapshot(&malformed);
        let deferred = defer(None, "5996103").await;
        assert_eq!(deferred, Ok(true), "an unparseable row defers");
        assert_eq!(snapshot(&malformed), before, "and is left as it was");
    }

    // R6 + M1: shutdown marking skips a hidden stale row without refreshing it,
    // and the next boot's reaper retires it.
    #[test]
    fn restart_marking_leaves_hidden_rows_to_the_next_boot_reaper() {
        let env = Env::new();
        let stale = env.seed(&row(5_996_011, None), STALE);
        env.seed(&row(5_996_012, None), 0);
        let before = snapshot(&stale);
        let mode = InflightRestartMode::DrainRestart;
        assert_eq!(
            super::super::mark_all_inflight_states_restart_mode_checked(&CLAUDE, mode),
            Ok(1)
        );
        assert_eq!(snapshot(&stale), before);

        crate::services::discord::runtime_store::set_process_generation_for_tests(Some(G + 1));
        let report = env.reap();
        assert_eq!((report.reaped_stale, report.kept), (1, 1), "{report:?}");
        assert!(!stale.exists());
    }

    // M3's route table covers the gate refusal; this covers the other verdicts.
    #[test]
    fn boot_reaper_retires_foreign_malformed_and_out_of_window_rows() {
        let env = Env::new();
        let [stale, malformed, foreign] = seed_retirable(&env);
        let drains = [(5_996_031, G - 2), (5_996_032, G - 1)].map(|(channel_id, generation)| {
            let mut state = row(channel_id, None);
            state.set_restart_mode(InflightRestartMode::DrainRestart);
            state.restart_generation = Some(generation);
            env.seed(&state, STALE)
        });
        let report = env.reap();
        let reaped = (
            report.reaped_stale,
            report.reaped_provider_mismatch,
            report.reaped_malformed,
        );
        assert_eq!((reaped, report.kept), ((2, 1, 1), 1), "{report:?}");
        assert!(
            [&stale, &malformed, &foreign, &drains[0]]
                .iter()
                .all(|path| !path.exists())
        );
        assert!(drains[1].exists(), "a drain row inside its window survives");
        assert!(
            malformed.with_extension("json.lock").exists(),
            "new lock sidecars survive the reaper"
        );
    }

    #[test]
    fn boot_reaper_removes_only_old_unlocked_orphan_sidecars() {
        use std::time::{Duration, SystemTime};

        let env = Env::new();
        let paired_row = env.seed(&row(5_996_040, None), 0);
        let locked_row = inflight_state_path(&env.dir(), &CLAUDE, 5_996_041);
        let paired = paired_row.with_extension("json.lock");
        let locked = locked_row.with_extension("json.lock");
        let dir = paired_row.parent().unwrap();
        let orphan = dir.join("5996042.json.lock");
        let recent = dir.join("5996043.json.lock");
        let now = SystemTime::now();
        let day = Duration::from_secs(24 * 60 * 60);
        for (path, age) in [(&paired, 8), (&locked, 8), (&orphan, 8), (&recent, 6)] {
            fs::File::create(path)
                .unwrap()
                .set_modified(now - day * age)
                .unwrap();
        }
        let held = lock_inflight_state_path(&locked_row).unwrap();

        let report = env.reap();

        assert!(
            !orphan.exists(),
            "an old unlocked orphan sidecar is removed"
        );
        assert!(locked.exists(), "a held sidecar is preserved");
        assert!(paired.exists(), "a sidecar with a JSON row is preserved");
        assert!(
            recent.exists(),
            "a sidecar younger than seven days is preserved"
        );
        assert_eq!(report.reaped_orphan_sidecars, 1);
        drop(held);
    }

    // W4: a cancelled first caller does not reopen the gate; the next caller
    // waits for the pass already running instead of starting a second one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn boot_reap_once_survives_a_cancelled_first_caller() {
        let guard = std::sync::Arc::new(BootReapOnce::default());
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let first = tokio::spawn({
            let guard = guard.clone();
            async move {
                let reap = move || {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    BootReapReport {
                        kept: 7,
                        ..BootReapReport::default()
                    }
                };
                guard.run_once(&CLAUDE, reap).await
            }
        });
        started_rx.await.unwrap();
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        let second = tokio::spawn({
            let guard = guard.clone();
            async move {
                guard
                    .run_once(&CLAUDE, || -> BootReapReport { panic!("second pass") })
                    .await
            }
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!second.is_finished(), "the running pass must be awaited");
        release_tx.send(()).unwrap();
        let second = second.await.unwrap();
        assert_eq!((second.already_ran, second.kept), (true, 7));
    }
}

#[cfg(all(test, unix))]
mod native_input_tests;
