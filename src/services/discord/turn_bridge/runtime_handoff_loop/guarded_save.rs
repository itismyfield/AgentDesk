//! #4259 PR-2a: identity-guarded save + outcome-conditional dirty policy for
//! the runtime-handoff loop's legacy tmux-wrapper `TmuxReady` stamp sites.
//! Split out of `runtime_handoff_loop.rs` so the parent stays below the giant
//! (>= 1000 prod LoC) threshold (codex r1).

use super::super::super::*;

#[cfg(any(test, feature = "test-support"))]
std::thread_local! {
    static TEST_ATOMIC_STAMP_FAILURE_COUNTDOWN: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub struct AtomicStampFailureGuard;

#[cfg(all(any(test, feature = "test-support"), unix))]
impl Drop for AtomicStampFailureGuard {
    fn drop(&mut self) {
        TEST_ATOMIC_STAMP_FAILURE_COUNTDOWN.set(None);
    }
}

#[cfg(any(test, feature = "test-support"))]
fn injected_atomic_stamp_failure() -> bool {
    TEST_ATOMIC_STAMP_FAILURE_COUNTDOWN.with(|countdown| match countdown.get() {
        Some(1) => {
            countdown.set(None);
            true
        }
        Some(remaining) => {
            countdown.set(Some(remaining - 1));
            false
        }
        None => false,
    })
}

/// Identity-guarded replacement for the legacy tmux-wrapper `TmuxReady` blind
/// `save_inflight_state`. The caller captures the expected 4-field identity
/// (`user_msg_id`, `started_at`, `tmux_session_name`, `turn_start_offset`)
/// before applying handoff mutations, so a decline means a concurrent turn
/// re-owned the channel between the snapshot and the write — exactly the
/// clobber this guard removes. `output_path` is NOT pinned
/// (restamp variant): a warm follow-up legitimately re-points the row at the
/// resolved legacy `/tmp` session path (`resolve_session_temp_path`;
/// claude.rs/codex.rs follow-up arms), which differs from the intake
/// seed (codex r1 on the strict variant).
///
/// A declined save (`RowAbsent` or any identity-mismatch variant) is surfaced
/// #4218 `channel_id` log key (the gate also logs the skip internally) and the
/// outcome is returned so the `TmuxReady` arm can keep its dirty marking
/// consistent with row ownership (see
/// [`tmux_ready_state_dirty_after_guarded_save`]).
pub(super) fn guarded_runtime_handoff_save(
    persisted_baseline: &InflightTurnState,
    inflight_state: &mut InflightTurnState,
    expected: &crate::services::discord::inflight::InflightTurnIdentity,
    channel_id: ChannelId,
    caller: &'static str,
) -> crate::services::discord::inflight::GuardedSaveOutcome {
    use crate::services::discord::inflight::{
        GuardedSaveOutcome, stamp_runtime_handoff_if_matches_identity,
    };
    let outcome = stamp_runtime_handoff_if_matches_identity(
        (persisted_baseline, &mut *inflight_state),
        expected,
        caller,
    );
    if outcome == GuardedSaveOutcome::IoError {
        inflight_state.clone_from(persisted_baseline);
    }
    if outcome == GuardedSaveOutcome::RowAbsent || outcome.is_identity_mismatch_legacy() {
        tracing::warn!(
            channel_id = channel_id.get(),
            caller,
            ?outcome,
            "inflight identity-guarded runtime-handoff save skipped; durable row no longer owned by this turn"
        );
    }
    outcome
}

/// Identity-guarded atomic stamp for runtime handoffs that may first-populate
/// `tmux_session_name`. The store validates the pre-mutation durable identity
/// and authority under the sidecar lock, then patches only runtime/session/
/// output/owner evidence. `RowAbsent` never creates a row: every bridge entry
/// path seeds or adopts the durable row before a runtime handoff can arrive.
pub(super) fn guarded_runtime_atomic_stamp(
    persisted_baseline: &InflightTurnState,
    inflight_state: &mut InflightTurnState,
    expected: &crate::services::discord::inflight::InflightTurnIdentity,
    channel_id: ChannelId,
    caller: &'static str,
) -> crate::services::discord::inflight::GuardedSaveOutcome {
    use crate::services::discord::inflight::{
        GuardedSaveOutcome, stamp_runtime_handoff_if_matches_identity,
    };
    #[cfg(any(test, feature = "test-support"))]
    if injected_atomic_stamp_failure() {
        inflight_state.clone_from(persisted_baseline);
        return GuardedSaveOutcome::IoError;
    }
    let outcome = stamp_runtime_handoff_if_matches_identity(
        (persisted_baseline, &mut *inflight_state),
        expected,
        caller,
    );
    if outcome == GuardedSaveOutcome::IoError {
        inflight_state.clone_from(persisted_baseline);
    }
    if outcome == GuardedSaveOutcome::RowAbsent || outcome.is_identity_mismatch_legacy() {
        tracing::warn!(
            channel_id = channel_id.get(),
            caller,
            ?outcome,
            "runtime-handoff atomic stamp skipped; durable row no longer owned by this turn"
        );
    }
    outcome
}

pub(super) struct RuntimeLocator {
    pub(super) kind: crate::services::agent_protocol::RuntimeHandoffKind,
    pub(super) output_path: String,
    pub(super) session_name: String,
    pub(super) session_id: Option<String>,
    pub(super) last_offset: u64,
    pub(super) caller: &'static str,
}

impl RuntimeLocator {
    pub(super) fn from_handoff(
        handoff: crate::services::agent_protocol::RuntimeHandoff,
    ) -> Option<Self> {
        use crate::services::agent_protocol::{RuntimeHandoff, RuntimeHandoffKind};
        let (kind, output_path, session_name, session_id, last_offset, caller) = match handoff {
            RuntimeHandoff::LegacyTmuxWrapper { .. } => return None,
            RuntimeHandoff::ClaudeTui {
                transcript_path,
                tmux_session_name,
                last_offset,
                ..
            } => (
                RuntimeHandoffKind::ClaudeTui,
                transcript_path,
                tmux_session_name,
                None,
                last_offset,
                "turn_bridge::runtime_handoff_loop::runtime_ready_claude_tui",
            ),
            RuntimeHandoff::CodexTui {
                rollout_path,
                thread_id,
                tmux_session_name,
                last_offset,
            } => (
                RuntimeHandoffKind::CodexTui,
                rollout_path,
                tmux_session_name,
                thread_id,
                last_offset,
                "turn_bridge::runtime_handoff_loop::runtime_ready_codex_tui",
            ),
            RuntimeHandoff::ProcessBackend {
                output_path,
                session_name,
                last_offset,
            } => (
                RuntimeHandoffKind::ProcessBackend,
                output_path,
                session_name,
                None,
                last_offset,
                "turn_bridge::runtime_handoff_loop::runtime_ready_process_backend",
            ),
        };
        Some(Self {
            kind,
            output_path,
            session_name,
            session_id,
            last_offset,
            caller,
        })
    }

    pub(super) fn stamp(
        self,
        inflight_state: &mut InflightTurnState,
        channel_id: ChannelId,
    ) -> crate::services::discord::inflight::GuardedSaveOutcome {
        let persisted_baseline = inflight_state.clone();
        let expected = crate::services::discord::inflight::InflightTurnIdentity::from_state(
            &persisted_baseline,
        );
        inflight_state.runtime_kind = Some(self.kind);
        inflight_state.tmux_session_name = Some(self.session_name);
        inflight_state.output_path = Some(self.output_path);
        if self.session_id.is_some() {
            inflight_state.session_id = self.session_id;
        }
        inflight_state.input_fifo_path = None;
        inflight_state.last_offset = self.last_offset;
        guarded_runtime_atomic_stamp(
            &persisted_baseline,
            inflight_state,
            &expected,
            channel_id,
            self.caller,
        )
    }
}

/// #4259 PR-2a (codex r1): the `TmuxReady` arm's dirty marking, made
/// conditional on the guarded-save outcome. The arm used to end with an
/// unconditional `state_dirty = true`, which re-queued the arm's mutations for
/// the stream loop's periodic BLIND dirty flush (`stream_tick.rs`
/// `save_inflight_state` tail) — so a skipped guarded save was immediately
/// undone by the flush clobbering the re-owned row with the stale snapshot,
/// reducing the guard to decoration.
///
/// - `Saved` → mark dirty (legacy behavior; later mutations still flush).
/// - `IoError` → preserve the pre-existing dirty bit. The handoff request is
///   requeued by the runtime loop; a generic stream flush must never retry its
///   identity-mutated local projection.
/// - `RowAbsent` / any identity mismatch → this turn no longer owns the row; do
///   newly mark the arm's mutations dirty (a pre-existing dirty flag from
///   earlier loop work is preserved — clearing it could drop an unrelated
///   pending flush).
/// - `None` (no guarded save ran on this pass: non-unix, no-Http, standby
///   without Http) → mark dirty (legacy behavior).
pub(super) fn tmux_ready_state_dirty_after_guarded_save(
    previous_state_dirty: bool,
    outcome: Option<crate::services::discord::inflight::GuardedSaveOutcome>,
) -> bool {
    use crate::services::discord::inflight::GuardedSaveOutcome;
    match outcome {
        Some(
            GuardedSaveOutcome::RowAbsent
            | GuardedSaveOutcome::AuthorityPinned
            | GuardedSaveOutcome::Unnameable
            | GuardedSaveOutcome::SuccessorOwned,
        ) => previous_state_dirty,
        Some(GuardedSaveOutcome::Saved) | None => true,
        Some(GuardedSaveOutcome::IoError) => previous_state_dirty,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::discord::inflight::{GuardedSaveOutcome, load_inflight_state};

    /// Mirrors the legacy tmux-wrapper `TmuxReady` stamp: a real (non-id-0)
    /// Discord turn whose durable row carries the intake-seeded
    /// `tmux_session_name` + `output_path`. The handoff re-persists the same
    /// identity, possibly restamping `output_path` (warm follow-up).
    fn tmux_ready_owner_state(channel_id: u64, user_msg_id: u64) -> InflightTurnState {
        let tmux = "AgentDesk-codex-adk-4259";
        let mut state = InflightTurnState::new(
            ProviderKind::Codex,
            channel_id,
            Some("adk-4259".to_string()),
            42_001,
            user_msg_id,
            18,
            "user prompt".to_string(),
            Some("session".to_string()),
            Some(tmux.to_string()),
            Some(format!("/seeded/{tmux}.jsonl")),
            Some(format!("/seeded/{tmux}.input")),
            512,
        );
        state.last_offset = 512;
        state
    }

    // #4259 PR-2a rework (codex r1): a warm follow-up hands off with the
    // RESOLVED legacy /tmp output path, which differs from the intake seed —
    // the restamp-tolerant guard must still land the same-turn stamp.
    #[test]
    fn tmux_ready_guarded_save_restamps_output_path_when_this_turn_still_owns_the_row() {
        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let temp = tempfile::TempDir::new().expect("runtime root");
        let _env_reset = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            temp.path(),
        );
        let channel = ChannelId::new(4_259_001);
        let mut state = tmux_ready_owner_state(channel.get(), 77_010);
        save_inflight_state(&state).expect("seed owner row");
        let baseline = state.clone();
        let expected =
            crate::services::discord::inflight::InflightTurnIdentity::from_state(&baseline);

        state.output_path = Some("/tmp/AgentDesk-codex-adk-4259.jsonl".to_string());
        state.last_offset = 4096;
        let outcome = guarded_runtime_handoff_save(
            &baseline,
            &mut state,
            &expected,
            channel,
            "turn_bridge::runtime_handoff_loop::tmux_ready_watcher_handoff",
        );
        assert_eq!(outcome, GuardedSaveOutcome::Saved);

        let persisted =
            load_inflight_state(&ProviderKind::Codex, channel.get()).expect("persisted row");
        assert_eq!(
            persisted.output_path.as_deref(),
            Some("/tmp/AgentDesk-codex-adk-4259.jsonl"),
            "warm-followup output_path restamp must land on the normal path"
        );
        assert_eq!(persisted.last_offset, 4096);
    }

    // #4755: the wrapper must compare against the identity captured before any
    // handoff mutation. If a future mutation changes an identity field before
    // this call, the durable row must be matched with the pre-mutation identity.
    #[test]
    fn tmux_ready_guarded_save_uses_explicit_pre_mutation_identity() {
        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let temp = tempfile::TempDir::new().expect("runtime root");
        let _env_reset = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            temp.path(),
        );
        let channel = ChannelId::new(4_755_001);
        let mut state = tmux_ready_owner_state(channel.get(), 77_010);
        save_inflight_state(&state).expect("seed owner row");
        let baseline = state.clone();
        let expected =
            crate::services::discord::inflight::InflightTurnIdentity::from_state(&baseline);

        state.turn_start_offset = Some(4_096);
        state.last_offset = 4_096;
        let outcome = guarded_runtime_handoff_save(
            &baseline,
            &mut state,
            &expected,
            channel,
            "turn_bridge::runtime_handoff_loop::tmux_ready_pre_mutation_identity",
        );
        assert_eq!(outcome, GuardedSaveOutcome::Saved);

        let persisted =
            load_inflight_state(&ProviderKind::Codex, channel.get()).expect("persisted row");
        assert_eq!(persisted.turn_start_offset, baseline.turn_start_offset);
        assert_eq!(persisted.last_offset, 4_096);
    }

    // #4259 PR-2a: the whole point of the guard — a CONCURRENT turn that
    // re-owned the channel between this turn's snapshot and its handoff write
    // must NOT be clobbered; the save skips with `SuccessorOwned`, leaves no
    // write, and the arm must not queue the stale snapshot for the blind dirty
    // flush either.
    #[test]
    fn tmux_ready_guarded_save_skips_and_does_not_clobber_a_re_owned_row() {
        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let temp = tempfile::TempDir::new().expect("runtime root");
        let _env_reset = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            temp.path(),
        );
        let channel = ChannelId::new(4_259_002);
        let mut snapshot = tmux_ready_owner_state(channel.get(), 77_010);
        let baseline = snapshot.clone();
        let expected =
            crate::services::discord::inflight::InflightTurnIdentity::from_state(&baseline);

        // A concurrent turn (different `user_msg_id`) re-owned the channel; its
        // row is on disk when this turn's stale handoff snapshot tries to write.
        let mut concurrent = tmux_ready_owner_state(channel.get(), 99_999);
        concurrent.last_offset = 8192;
        save_inflight_state(&concurrent).expect("seed re-owned row");

        let outcome = guarded_runtime_handoff_save(
            &baseline,
            &mut snapshot,
            &expected,
            channel,
            "turn_bridge::runtime_handoff_loop::tmux_ready_watcher_handoff",
        );
        assert!(outcome.is_identity_mismatch_legacy());

        let persisted =
            load_inflight_state(&ProviderKind::Codex, channel.get()).expect("persisted row");
        assert_eq!(
            persisted.user_msg_id, 99_999,
            "concurrent turn's row must not be clobbered"
        );
        assert_eq!(persisted.last_offset, 8192);
        assert_eq!(persisted.request_owner_user_id, 42_001);

        // codex r1: a skipped save must not re-arm the arm's dirty marking —
        // otherwise the stream_tick blind dirty flush would write the stale
        // snapshot anyway and the guard would be decoration.
        assert!(
            !tmux_ready_state_dirty_after_guarded_save(false, Some(outcome)),
            "mismatch outcome must not queue the stale snapshot for the dirty flush"
        );
    }

    // #4259 R8: outcome → dirty policy table. RowAbsent/mismatch/IoError never
    // NEWLY mark dirty (but preserve an earlier mark); the runtime frame itself
    // is the IoError retry, not a generic flush of identity-mutated local state.
    #[test]
    fn tmux_ready_dirty_marking_follows_guarded_save_outcome() {
        use GuardedSaveOutcome::*;
        for lost in [
            RowAbsent,
            AuthorityPinned,
            Unnameable,
            SuccessorOwned,
            IoError,
        ] {
            assert!(!tmux_ready_state_dirty_after_guarded_save(
                false,
                Some(lost)
            ));
            assert!(
                tmux_ready_state_dirty_after_guarded_save(true, Some(lost)),
                "an earlier pending flush must not be dropped"
            );
        }
        for kept in [Some(Saved), None] {
            assert!(tmux_ready_state_dirty_after_guarded_save(false, kept));
            assert!(tmux_ready_state_dirty_after_guarded_save(true, kept));
        }
    }
}
