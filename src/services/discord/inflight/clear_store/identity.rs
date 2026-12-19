use super::*;
use crate::services::turn_orchestrator::policy_close::{PolicyClear, PolicyReceipt};

#[path = "operator_disposition.rs"]
mod operator_disposition;
pub(in crate::services::discord) use operator_disposition::operator_disposition_remove_pinned;

pub fn clear_inflight_state_if_matches_identity_in_root(
    root: &std::path::Path,
    provider: &ProviderKind,
    channel_id: u64,
    expected: &InflightTurnIdentity,
) -> GuardedClearOutcome {
    clear_inflight_state_if_matches_identity_turn_nonce_in_root(
        root, provider, channel_id, expected, None,
    )
}

pub(in crate::services::discord) fn clear_inflight_state_if_matches_identity_returning_row_in_root(
    root: &std::path::Path,
    provider: &ProviderKind,
    channel_id: u64,
    expected: &InflightTurnIdentity,
) -> (GuardedClearOutcome, Option<InflightTurnState>) {
    clear_matching_row(root, provider, channel_id, |_| Some(expected.clone()))
}

#[cfg(unix)]
pub fn unwind_untouched_start(
    provider: &ProviderKind,
    channel_id: u64,
    anchor: u64,
    token: &crate::services::provider::CancelToken,
) {
    let Some(nonce) = token.turn_nonce().filter(|n| !n.is_empty()) else {
        return;
    };
    if !crate::services::provider::herdr_before_start::seal_untouched_exit(token) {
        return;
    }
    let Some(root) = inflight_runtime_root() else {
        return;
    };
    let generation = crate::services::discord::runtime_store::process_generation();
    let (outcome, _) = clear_matching_row(&root, provider, channel_id, |row| {
        (row.turn_nonce.as_deref() == Some(nonce)
            && row.user_msg_id == anchor
            && row.born_generation == generation)
            .then(|| InflightTurnIdentity::from_state(row))
    });
    tracing::info!(
        channel_id,
        turn_nonce = nonce,
        ?outcome,
        "herdr start held before its first key: own row rewind"
    );
}

fn clear_matching_row(
    root: &std::path::Path,
    provider: &ProviderKind,
    channel_id: u64,
    select: impl FnOnce(&InflightTurnState) -> Option<InflightTurnIdentity>,
) -> (GuardedClearOutcome, Option<InflightTurnState>) {
    let path = inflight_state_path(root, provider, channel_id);
    let Ok(_lock) = lock_inflight_state_path(&path) else {
        return (GuardedClearOutcome::IoError, None);
    };
    let Ok(data) = fs::read_to_string(&path) else {
        return (GuardedClearOutcome::Missing, None);
    };
    if super::super::raw_before_start_receipt(&data) {
        return (GuardedClearOutcome::IoError, None);
    }
    let Ok(state) = serde_json::from_str::<InflightTurnState>(&data) else {
        return (GuardedClearOutcome::Missing, None);
    };
    let Some(expected) = select(&state) else {
        return (GuardedClearOutcome::UserMsgMismatch, None);
    };
    let outcome = guarded_identity_clear_outcome(&state, &expected, None);
    if outcome != GuardedClearOutcome::Cleared {
        return (outcome, None);
    }
    remove_identity_matched_state(
        &path,
        provider,
        channel_id,
        &expected,
        state,
        "clear_inflight_state_if_matches_identity",
    )
}

fn guarded_identity_clear_outcome(
    state: &InflightTurnState,
    expected: &InflightTurnIdentity,
    expected_turn_nonce: Option<&str>,
) -> GuardedClearOutcome {
    if state.restart_mode.is_some() {
        return GuardedClearOutcome::PlannedRestartSkipped;
    }
    if state.rebind_origin {
        return GuardedClearOutcome::RebindOriginSkipped;
    }
    // #5464 B3 — an UNNAMEABLE identity is never a match. When `user_msg_id` is
    // 0 AND the `turn_start_offset` disambiguator is gone, `matches_state` has
    // no axis left that RELIABLY separates two id-0 turns of one channel
    // (`started_at` collides at 1-second resolution, `tmux_session_name` is the
    // shared pane), so with those two axes equal it
    // folds one turn's identity onto another turn's row, and the clear deletes
    // a LIVE row mid-turn, after which that turn's terminal is suppressed as
    // `no_inflight_row`.
    //
    // Deliberately NOT a blanket id-0 refusal: #3161 established that an id-0
    // turn must still clean up its OWN row (the dedicated
    // `clear_inflight_state_if_matches_zero_owned` path), and the watcher
    // terminal-commit, TUI-direct and stall-exit paths all clear id-0 rows that
    // still carry their offset. Only the conjunction is refused — the same
    // shape every save_store identity gate uses.
    //
    // Cost of the refusal: a legacy id-0 row whose on-disk JSON predates
    // `turn_start_offset` (field added 2026-04-16; read back as `None` through
    // `#[serde(default)]`) is refused at all five identity-guarded entry
    // points. It is not stranded: `clear_inflight_state_if_matches_zero_owned`
    // in `clear_store/mod.rs` never enters this chokepoint and clears on the
    // on-disk `user_msg_id == 0` alone, so recovery self-cleanup still lands.
    if expected.is_unnameable() {
        return GuardedClearOutcome::UserMsgMismatch;
    }
    if !expected.matches_state(state) || !turn_nonce_matches(expected_turn_nonce, state) {
        return GuardedClearOutcome::UserMsgMismatch;
    }
    GuardedClearOutcome::Cleared
}

fn remove_identity_matched_state(
    path: &std::path::Path,
    provider: &ProviderKind,
    channel_id: u64,
    expected: &InflightTurnIdentity,
    state: InflightTurnState,
    reason: &'static str,
) -> (GuardedClearOutcome, Option<InflightTurnState>) {
    if receipt_protected_path(path) {
        return (GuardedClearOutcome::IoError, None);
    }
    remove_identity_matched_state_unchecked(path, provider, channel_id, expected, state, reason)
}

fn remove_identity_matched_state_unchecked(
    path: &std::path::Path,
    provider: &ProviderKind,
    channel_id: u64,
    expected: &InflightTurnIdentity,
    state: InflightTurnState,
    reason: &'static str,
) -> (GuardedClearOutcome, Option<InflightTurnState>) {
    log_inflight_remove(provider, channel_id, state.user_msg_id, reason, path);
    match crate::services::discord::inflight::row_removed::unlink(path, || fs::remove_file(path)) {
        Ok(()) => (GuardedClearOutcome::Cleared, Some(state)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            (GuardedClearOutcome::Missing, None)
        }
        Err(error) => {
            tracing::warn!(
                provider = %provider.as_str(),
                channel_id,
                expected_user_msg_id = expected.user_msg_id,
                error = %error,
                "inflight identity-guarded clear remove_file failed; treating as IoError so sweeper retries"
            );
            (GuardedClearOutcome::IoError, None)
        }
    }
}

pub(in crate::services::discord) fn turn_nonce_matches(
    expected_turn_nonce: Option<&str>,
    state: &InflightTurnState,
) -> bool {
    match (
        expected_turn_nonce.filter(|value| !value.is_empty()),
        state
            .turn_nonce
            .as_deref()
            .filter(|value| !value.is_empty()),
    ) {
        (Some(expected), Some(actual)) => expected == actual,
        _ => true,
    }
}

fn clear_inflight_state_if_matches_identity_turn_nonce_impl_in_root(
    root: &std::path::Path,
    provider: &ProviderKind,
    channel_id: u64,
    expected: &InflightTurnIdentity,
    (expected_turn_nonce, exact_nonce): (Option<&str>, bool),
    reconcile_current_generation: Option<u64>,
    before_remove: impl FnOnce(&InflightTurnState) -> bool,
) -> ReconcileClearOutcome {
    let path = inflight_state_path(root, provider, channel_id);
    let Ok(_lock) = lock_inflight_state_path(&path) else {
        return ReconcileClearOutcome::Delegated(GuardedClearOutcome::IoError);
    };
    let Ok(data) = super::snapshot::read_row(provider, channel_id, &path) else {
        return ReconcileClearOutcome::Delegated(GuardedClearOutcome::Missing);
    };
    if super::super::raw_before_start_receipt(&data) {
        return ReconcileClearOutcome::Delegated(GuardedClearOutcome::IoError);
    }
    let Ok(state) = super::snapshot::parse_row(provider, channel_id, &data) else {
        return ReconcileClearOutcome::Delegated(GuardedClearOutcome::Missing);
    };
    let actual_nonce = state.turn_nonce.as_deref().unwrap_or_default();
    if exact_nonce && expected_turn_nonce.unwrap_or_default() != actual_nonce {
        return ReconcileClearOutcome::Delegated(GuardedClearOutcome::UserMsgMismatch);
    }
    if reconcile_current_generation.is_some_and(|current| state.born_in_generation(current)) {
        // The refusal reports the generation of THIS row — the one just read
        // under the lock — not the caller's snapshot (#5462 S5 r2).
        return ReconcileClearOutcome::LiveGenerationSkipped {
            fresh_born_generation: state.born_generation,
        };
    }
    let outcome = guarded_identity_clear_outcome(&state, expected, expected_turn_nonce);
    if outcome != GuardedClearOutcome::Cleared {
        return ReconcileClearOutcome::Delegated(outcome);
    }
    if receipt_protected_path(&path) || !before_remove(&state) {
        return ReconcileClearOutcome::Delegated(GuardedClearOutcome::IoError);
    }
    let reason = "clear_inflight_state_if_matches_identity";
    let (outcome, _) = remove_identity_matched_state_unchecked(
        &path, provider, channel_id, expected, state, reason,
    );
    ReconcileClearOutcome::Delegated(outcome)
}

pub(in crate::services::discord) fn clear_inflight_state_if_matches_identity_turn_nonce_in_root(
    root: &std::path::Path,
    provider: &ProviderKind,
    channel_id: u64,
    expected: &InflightTurnIdentity,
    expected_turn_nonce: Option<&str>,
) -> GuardedClearOutcome {
    match clear_inflight_state_if_matches_identity_turn_nonce_impl_in_root(
        root,
        provider,
        channel_id,
        expected,
        (expected_turn_nonce, false),
        None,
        |_| true,
    ) {
        ReconcileClearOutcome::Delegated(outcome) => outcome,
        ReconcileClearOutcome::LiveGenerationSkipped { .. } => {
            unreachable!("the ordinary identity clear never enables the reconcile gate")
        }
    }
}

pub(super) fn clear_inflight_state_if_matches_identity_turn_nonce_for_reconcile_in_root(
    root: &std::path::Path,
    provider: &ProviderKind,
    channel_id: u64,
    expected: &InflightTurnIdentity,
    expected_turn_nonce: Option<&str>,
    current_generation: u64,
) -> ReconcileClearOutcome {
    clear_inflight_state_if_matches_identity_turn_nonce_impl_in_root(
        root,
        provider,
        channel_id,
        expected,
        (expected_turn_nonce, false),
        Some(current_generation),
        |_| true,
    )
}

#[cfg(unix)]
pub(in crate::services::discord) fn commit_hold_bound_release(
    provider: &ProviderKind,
    channel: u64,
    (turn, nonce): (u64, &str),
    expected: Option<&InflightTurnIdentity>,
    pending: &std::path::Path,
    before_remove: impl FnOnce(&InflightTurnState) -> bool,
) -> Result<GuardedClearOutcome, String> {
    use crate::services::discord::runtime_store::{self, durable_publish::sync_moved};

    let root = runtime_store::runtime_root().ok_or("runtime root unavailable")?;
    let inflight_root = inflight_runtime_root().ok_or("inflight root unavailable")?;
    let path = inflight_state_path(&inflight_root, provider, channel);
    let _lock = lock_inflight_state_path(&path)?;
    let bytes = match fs::read_to_string(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let receipt = pending.with_extension("json");
            fs::rename(pending, &receipt).map_err(|error| error.to_string())?;
            sync_moved(&root, pending, &receipt);
            return Ok(GuardedClearOutcome::Missing);
        }
        Err(error) => return Err(error.to_string()),
    };
    if super::super::raw_before_start_receipt(&bytes) {
        return Err("inflight row carries a before-start receipt".into());
    }
    let row = super::snapshot::parse_row(provider, channel, &bytes)
        .map_err(|_| "inflight row unreadable")?;
    let observed = InflightTurnIdentity::from_state(&row);
    if row.turn_nonce.as_deref() != Some(nonce)
        || row.effective_finalizer_turn_id() != turn
        || guarded_identity_clear_outcome(&row, expected.unwrap_or(&observed), Some(nonce))
            != GuardedClearOutcome::Cleared
        || receipt_protected_path(&path)
    {
        return Err("inflight row no longer permits hold-bound release".into());
    }
    if !before_remove(&row) {
        return Err("hold-bound placeholder retirement failed".into());
    }
    // Moving the guarded row both clears it and proves which pending notice committed.
    let proof = pending.with_extension("released");
    log_inflight_remove(
        provider,
        channel,
        row.user_msg_id,
        "hold_bound_release",
        &path,
    );
    crate::services::discord::inflight::row_removed::unlink(&path, || {
        fs::rename(&path, &proof)?;
        sync_moved(&root, &path, &proof);
        Ok(())
    })
    .map_err(|error| error.to_string())?;
    Ok(GuardedClearOutcome::Cleared)
}

pub fn clear_inflight_state_for_captured_episode(
    provider: &ProviderKind,
    channel_id: u64,
    expected: &InflightTurnIdentity,
    nonce: Option<&str>,
) -> GuardedClearOutcome {
    clear_inflight_state_for_captured_episode_with(provider, channel_id, expected, nonce, |_| true)
}

pub(in crate::services::discord) fn clear_inflight_state_for_captured_episode_with(
    provider: &ProviderKind,
    channel_id: u64,
    expected: &InflightTurnIdentity,
    captured_nonce: Option<&str>,
    before_remove: impl FnOnce(&InflightTurnState) -> bool,
) -> GuardedClearOutcome {
    let Some(root) = inflight_runtime_root() else {
        return GuardedClearOutcome::Missing;
    };
    match clear_inflight_state_if_matches_identity_turn_nonce_impl_in_root(
        &root,
        provider,
        channel_id,
        expected,
        (captured_nonce, true),
        None,
        before_remove,
    ) {
        ReconcileClearOutcome::Delegated(outcome) => outcome,
        _ => unreachable!("captured episode clear does not use reconcile generation policy"),
    }
}

/// Clears a restart-settled admitted Herdr row only while the locked fresh row is still that
/// episode: its nonce, a prior generation, its kind, anchor and save generation, and its delivery
/// ack, its recorded receipt mark, or, with `o_body`, O still owning the destination body that
/// row would have delivered.
#[cfg(unix)]
pub(in crate::services::discord) fn clear_admitted_restart_terminal(
    provider: &ProviderKind,
    snapshot: &InflightTurnState,
    nonce: &str,
    current_generation: u64,
    o_body: bool,
) -> GuardedClearOutcome {
    let Some(root) = inflight_runtime_root() else {
        return GuardedClearOutcome::Missing;
    };
    let path = inflight_state_path(&root, provider, snapshot.channel_id);
    let Ok(_lock) = lock_inflight_state_path(&path) else {
        return GuardedClearOutcome::IoError;
    };
    let Ok(data) = fs::read_to_string(&path) else {
        return GuardedClearOutcome::Missing;
    };
    if raw_before_start_receipt(&data) {
        return GuardedClearOutcome::IoError;
    }
    let Ok(fresh) = serde_json::from_str::<InflightTurnState>(&data) else {
        return GuardedClearOutcome::Missing;
    };
    let pin = crate::services::discord::inflight::InflightEpisodePin::from_state(snapshot);
    let other_kind =
        fresh.tui_terminal_kind.is_none() || fresh.tui_terminal_kind != snapshot.tui_terminal_kind;
    let o_owned = o_body
        && crate::services::discord::turn_bridge::before_start_stop::o_owns_body(&fresh)
            == Some(true);
    if nonce.is_empty()
        || fresh.turn_nonce.as_deref() != Some(nonce)
        || fresh.born_in_generation(current_generation)
        || other_kind
        || !(fresh.terminal_delivery_committed || o_owned || fresh.terminal_receipt.is_some())
        || fresh.save_generation != snapshot.save_generation
        || !pin.matches_state(&fresh)
    {
        return GuardedClearOutcome::UserMsgMismatch;
    }
    let expected = InflightTurnIdentity::from_state(snapshot);
    let outcome = guarded_identity_clear_outcome(&fresh, &expected, Some(nonce));
    if outcome != GuardedClearOutcome::Cleared {
        return outcome;
    }
    let reason = "clear_admitted_restart_terminal";
    remove_identity_matched_state(
        &path,
        provider,
        snapshot.channel_id,
        &expected,
        fresh,
        reason,
    )
    .0
}

impl InflightTurnState {
    /// Clears the row of a restart-settled policy receipt only while the locked fresh row is still
    /// this snapshot's delivered receipt row of a prior generation.
    #[cfg(unix)]
    pub(in crate::services::discord) fn clear_before_start_receipt(
        &self,
        current_generation: u64,
    ) -> GuardedClearOutcome {
        let (Some(root), Some(provider)) = (inflight_runtime_root(), self.provider_kind()) else {
            return GuardedClearOutcome::Missing;
        };
        let path = inflight_state_path(&root, &provider, self.channel_id);
        let Ok(_lock) = lock_inflight_state_path(&path) else {
            return GuardedClearOutcome::IoError;
        };
        self.clear_before_start_receipt_locked(&path, &provider, |fresh| {
            self.before_start_receipt_clearable(fresh, current_generation)
        })
    }

    /// Hands the row the shown notice's ACK returned to the policy close's mailbox step, the
    /// only place its receipt clears.
    pub fn into_policy_receipt(self, generation: u64) -> Box<dyn PolicyReceipt> {
        Box::new(AckedPolicyReceipt {
            acked: self,
            generation,
        })
    }

    /// The fresh read, receipt checks and exact unlink, for a caller already holding the row.
    fn clear_before_start_receipt_locked(
        &self,
        path: &std::path::Path,
        provider: &ProviderKind,
        clearable: impl FnOnce(&InflightTurnState) -> bool,
    ) -> GuardedClearOutcome {
        // Only a row that is not there is Missing; one that cannot be read or parsed stays held.
        let data = match fs::read_to_string(path) {
            Ok(data) => data,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return GuardedClearOutcome::Missing;
            }
            Err(_) => return GuardedClearOutcome::IoError,
        };
        let Ok(fresh) = serde_json::from_str::<InflightTurnState>(&data) else {
            return GuardedClearOutcome::IoError;
        };
        if !clearable(&fresh) {
            return GuardedClearOutcome::UserMsgMismatch;
        }
        let expected = InflightTurnIdentity::from_state(self);
        let outcome = guarded_identity_clear_outcome(&fresh, &expected, self.turn_nonce.as_deref());
        if outcome != GuardedClearOutcome::Cleared {
            return outcome;
        }
        let reason = "clear_before_start_receipt";
        remove_identity_matched_state_unchecked(
            path,
            provider,
            self.channel_id,
            &expected,
            fresh,
            reason,
        )
        .0
    }
}

/// The exact live receipt a policy close may clear: the acked row and its admitting generation.
struct AckedPolicyReceipt {
    acked: InflightTurnState,
    generation: u64,
}

impl PolicyReceipt for AckedPolicyReceipt {
    fn channel(&self) -> u64 {
        self.acked.channel_id
    }

    /// Never waits on the row lock: the mailbox step calling it must keep serving its queue.
    fn try_clear(&self) -> PolicyClear {
        let acked = &self.acked;
        let (Some(root), Some(provider)) = (inflight_runtime_root(), acked.provider_kind()) else {
            return PolicyClear::Io;
        };
        let path = inflight_state_path(&root, &provider, acked.channel_id);
        use super::super::store::{TryLockRefusal, try_lock_inflight_state_path_typed};
        let _lock = match try_lock_inflight_state_path_typed(&path) {
            Ok(lock) => lock,
            Err(TryLockRefusal::Contended) => return PolicyClear::LockBusy,
            Err(TryLockRefusal::Failed(_)) => return PolicyClear::Io,
        };
        let outcome = acked.clear_before_start_receipt_locked(&path, &provider, |fresh| {
            crate::services::provider::cancel_token_claude_interrupt::herdr_stop_settlement_available()
                && acked.before_start_policy_receipt_clearable(fresh, self.generation)
        });
        match outcome {
            GuardedClearOutcome::Cleared => PolicyClear::Cleared,
            GuardedClearOutcome::Missing => PolicyClear::Missing,
            GuardedClearOutcome::UserMsgMismatch => PolicyClear::Mismatch,
            GuardedClearOutcome::IoError => PolicyClear::Io,
            _ => PolicyClear::Skipped,
        }
    }
}

fn clear_rebind_origin_inflight_state_if_matches_identity_impl_in_root(
    root: &std::path::Path,
    provider: &ProviderKind,
    channel_id: u64,
    expected: &InflightTurnIdentity,
    expected_turn_nonce: Option<&str>,
    reconcile_current_generation: Option<u64>,
) -> super::reconcile_gate::ReconcileClearOutcome {
    use super::reconcile_gate::ReconcileClearOutcome;

    let path = inflight_state_path(root, provider, channel_id);
    let Ok(_lock) = lock_inflight_state_path(&path) else {
        return ReconcileClearOutcome::Delegated(GuardedClearOutcome::IoError);
    };
    let Ok(data) = fs::read_to_string(&path) else {
        return ReconcileClearOutcome::Delegated(GuardedClearOutcome::Missing);
    };
    if super::super::raw_before_start_receipt(&data) {
        return ReconcileClearOutcome::Delegated(GuardedClearOutcome::IoError);
    }
    let Ok(state) = serde_json::from_str::<InflightTurnState>(&data) else {
        return ReconcileClearOutcome::Delegated(GuardedClearOutcome::Missing);
    };
    if reconcile_current_generation.is_some_and(|current| state.born_in_generation(current)) {
        // Same fresh-row reporting contract as the turn-nonce fence above.
        return ReconcileClearOutcome::LiveGenerationSkipped {
            fresh_born_generation: state.born_generation,
        };
    }
    // #5464 B3: this rebind path decides on `rebind_origin && matches_state &&
    // nonce` WITHOUT the chokepoint's `is_unnameable` refusal, deliberately.
    // Every production rebind-origin row is born through
    // `InflightTurnState::new`, which stamps `turn_start_offset:
    // Some(last_offset)` (`model.rs`); neither
    // `build_external_adopted_inflight_state` (`recovery_engine/manual_rebind`)
    // nor `build_monitor_triggered_inflight_state` (`tmux.rs`) touches that
    // field, and the monitor path re-stamps `Some(turn_start_offset)`
    // (`tmux/monitor_auto_turn_inflight.rs`). No production site assigns
    // `None`. The only `None` a rebind row can carry is a pre-2026-04-16
    // on-disk row read through `#[serde(default)]`, and `matches_state`
    // compares the offset by exact `Option` equality, so an unnameable
    // `expected` can only ever match THAT legacy row — the rollback owner's
    // OWN row, which refusing would strand (the reverted revision-1 shape).
    let outcome = if state.restart_mode.is_some() {
        GuardedClearOutcome::PlannedRestartSkipped
    } else if !state.rebind_origin
        || !expected.matches_state(&state)
        || !turn_nonce_matches(expected_turn_nonce, &state)
    {
        GuardedClearOutcome::UserMsgMismatch
    } else {
        GuardedClearOutcome::Cleared
    };
    if outcome != GuardedClearOutcome::Cleared {
        return ReconcileClearOutcome::Delegated(outcome);
    }
    ReconcileClearOutcome::Delegated(
        remove_identity_matched_state(
            &path,
            provider,
            channel_id,
            expected,
            state,
            "clear_rebind_origin_inflight_state_if_matches_identity",
        )
        .0,
    )
}

pub(in crate::services::discord) fn clear_rebind_origin_inflight_state_if_matches_identity_in_root(
    root: &std::path::Path,
    provider: &ProviderKind,
    channel_id: u64,
    expected: &InflightTurnIdentity,
    expected_turn_nonce: Option<&str>,
) -> GuardedClearOutcome {
    match clear_rebind_origin_inflight_state_if_matches_identity_impl_in_root(
        root,
        provider,
        channel_id,
        expected,
        expected_turn_nonce,
        None,
    ) {
        super::reconcile_gate::ReconcileClearOutcome::Delegated(outcome) => outcome,
        super::reconcile_gate::ReconcileClearOutcome::LiveGenerationSkipped { .. } => {
            unreachable!("the ordinary rebind clear never enables the reconcile gate")
        }
    }
}

pub(super) fn clear_rebind_origin_inflight_state_if_matches_identity_for_reconcile_in_root(
    root: &std::path::Path,
    provider: &ProviderKind,
    channel_id: u64,
    expected: &InflightTurnIdentity,
    expected_turn_nonce: Option<&str>,
    current_generation: u64,
) -> super::reconcile_gate::ReconcileClearOutcome {
    clear_rebind_origin_inflight_state_if_matches_identity_impl_in_root(
        root,
        provider,
        channel_id,
        expected,
        expected_turn_nonce,
        Some(current_generation),
    )
}

#[cfg(test)]
mod tests {
    use super::super::reconcile_gate::ReconcileClearOutcome;
    use super::*;

    struct Fixture {
        _env: crate::config::TestEnvVarGuard,
        _temp: tempfile::TempDir,
        root: std::path::PathBuf,
        path: std::path::PathBuf,
        row: InflightTurnState,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let env = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
            let root = temp.path().join("runtime").join("discord_inflight");
            assert_eq!(inflight_runtime_root().as_ref(), Some(&root));
            let mut row = InflightTurnState::new(
                ProviderKind::Claude,
                576_701,
                None,
                42,
                123,
                0,
                "strict clear fixture".into(),
                None,
                Some("strict-clear-test".into()),
                None,
                None,
                0,
            );
            row.started_at = "2026-09-07T00:00:00Z".into();
            row.turn_start_offset = Some(10);
            row.turn_nonce = Some("episode-a".into());
            row.born_generation = 9;
            let path = inflight_state_path(&root, &ProviderKind::Claude, row.channel_id);
            Self {
                _env: env,
                _temp: temp,
                root,
                path,
                row,
            }
        }

        fn seed(&self, row: &InflightTurnState) -> Vec<u8> {
            // Keep missing/empty legacy nonces exactly as serialized in the fixture.
            fs::create_dir_all(self.path.parent().unwrap()).unwrap();
            let _lock = lock_inflight_state_path(&self.path).unwrap();
            let bytes = serde_json::to_vec(row).unwrap();
            fs::write(&self.path, &bytes).unwrap();
            bytes
        }

        fn captured_clear(&self, captured_nonce: Option<&str>) -> GuardedClearOutcome {
            crate::services::discord::inflight::clear_inflight_state_for_captured_episode(
                &ProviderKind::Claude,
                self.row.channel_id,
                &InflightTurnIdentity::from_state(&self.row),
                captured_nonce,
            )
        }

        fn assert_preserved(&self, bytes: &[u8]) {
            assert_eq!(fs::read(&self.path).unwrap(), bytes);
        }
    }

    #[test]
    fn captured_episode_clears_its_matching_row() {
        let fixture = Fixture::new();
        fixture.seed(&fixture.row);
        assert_eq!(
            fixture.captured_clear(Some("episode-a")),
            GuardedClearOutcome::Cleared
        );
        assert!(!fixture.path.exists());
        assert_eq!(
            fixture.captured_clear(Some("episode-a")),
            GuardedClearOutcome::Missing
        );
    }

    /// #5464 B3 closing test. An UNNAMEABLE row — `user_msg_id == 0` with its
    /// `turn_start_offset` disambiguator gone — is live: the turn is running,
    /// but nothing in the identity distinguishes it from another id-0 turn of
    /// the same channel. Before the guard, one turn's identity folded onto a
    /// DIFFERENT turn's row and the clear deleted it mid-turn, after which that
    /// turn's terminal was suppressed as `no_inflight_row`.
    #[test]
    fn unnameable_identity_never_matches_a_foreign_row_mid_turn_5464() {
        let fixture = Fixture::new();

        // Two genuinely different turns. They differ in `turn_nonce` and
        // `user_text`, neither of which `InflightTurnIdentity` carries.
        let mut turn_a = fixture.row.clone();
        turn_a.user_msg_id = 0;
        turn_a.turn_start_offset = None;
        turn_a.turn_nonce = Some("episode-a".into());

        let mut turn_b = turn_a.clone();
        turn_b.turn_nonce = Some("episode-b".into());
        turn_b.user_text = "a later, still-running turn".into();

        let identity_a = InflightTurnIdentity::from_state(&turn_a);
        assert!(identity_a.is_unnameable());
        // The real degeneracy: turn A's identity folds onto turn B's row. This
        // is a CROSS-turn comparison, not a row against itself.
        assert!(
            identity_a.matches_state(&turn_b),
            "all four axes collapse once the id is 0 and the offset is gone"
        );

        for site in [
            "identity",
            "identity_turn_nonce",
            "returning_row",
            "captured_episode",
            "reconcile",
        ] {
            // Turn B's row is on disk; turn A tries to clear with its identity.
            let bytes = fixture.seed(&turn_b);
            let outcome = match site {
                "identity" => clear_inflight_state_if_matches_identity_in_root(
                    &fixture.root,
                    &ProviderKind::Claude,
                    turn_b.channel_id,
                    &identity_a,
                ),
                "identity_turn_nonce" => {
                    clear_inflight_state_if_matches_identity_turn_nonce_in_root(
                        &fixture.root,
                        &ProviderKind::Claude,
                        turn_b.channel_id,
                        &identity_a,
                        None,
                    )
                }
                "returning_row" => {
                    clear_inflight_state_if_matches_identity_returning_row_in_root(
                        &fixture.root,
                        &ProviderKind::Claude,
                        turn_b.channel_id,
                        &identity_a,
                    )
                    .0
                }
                "captured_episode" => {
                    crate::services::discord::inflight::clear_inflight_state_for_captured_episode(
                        &ProviderKind::Claude,
                        turn_b.channel_id,
                        &identity_a,
                        None,
                    )
                }
                "reconcile" => {
                    match clear_inflight_state_if_matches_identity_turn_nonce_for_reconcile_in_root(
                        &fixture.root,
                        &ProviderKind::Claude,
                        turn_b.channel_id,
                        &identity_a,
                        None,
                        10,
                    ) {
                        ReconcileClearOutcome::Delegated(outcome) => outcome,
                        other => panic!("{site}: unexpected {other:?}"),
                    }
                }
                _ => unreachable!(),
            };
            assert_eq!(outcome, GuardedClearOutcome::UserMsgMismatch, "{site}");
            fixture.assert_preserved(&bytes);
        }
    }

    #[test]
    fn captured_episode_preserves_a_foreign_nonce() {
        let fixture = Fixture::new();
        let mut successor = fixture.row.clone();
        successor.turn_nonce = Some("episode-b".into());
        let bytes = fixture.seed(&successor);
        assert_eq!(
            fixture.captured_clear(Some("episode-a")),
            GuardedClearOutcome::UserMsgMismatch
        );
        fixture.assert_preserved(&bytes);
    }
}
