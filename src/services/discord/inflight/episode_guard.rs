//! Lock-held exact episode guard for multi-step recovery mutations.

use super::*;

/// Exact, immutable provider-episode identity used by automatic recovery.
/// Includes every row axis consumed by the guarded handoff; mutable progress
/// fields remain outside the identity and are read from the lock-held state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::services::discord) struct InflightEpisodePin {
    provider: String,
    channel_id: u64,
    channel_name: Option<String>,
    request_owner_user_id: u64,
    user_msg_id: u64,
    current_msg_id: u64,
    finalizer_turn_id: u64,
    started_at: String,
    tmux_session_name: Option<String>,
    session_id: Option<String>,
    output_path: Option<String>,
    input_fifo_path: Option<String>,
    runtime_kind: Option<crate::services::agent_protocol::RuntimeHandoffKind>,
    relay_owner_kind: RelayOwnerKind,
    turn_start_offset: Option<u64>,
    born_generation: u64,
    turn_nonce: Option<String>,
    terminal_delivery_committed: bool,
}

impl InflightEpisodePin {
    pub(in crate::services::discord) fn from_state(state: &InflightTurnState) -> Self {
        Self {
            provider: state.provider.clone(),
            channel_id: state.channel_id,
            channel_name: state.channel_name.clone(),
            request_owner_user_id: state.request_owner_user_id,
            user_msg_id: state.user_msg_id,
            current_msg_id: state.current_msg_id,
            finalizer_turn_id: state.finalizer_turn_id,
            started_at: state.started_at.clone(),
            tmux_session_name: state.tmux_session_name.clone(),
            session_id: state.session_id.clone(),
            output_path: state.output_path.clone(),
            input_fifo_path: state.input_fifo_path.clone(),
            runtime_kind: state.runtime_kind,
            relay_owner_kind: state.effective_relay_owner_kind(),
            turn_start_offset: state.turn_start_offset,
            born_generation: state.born_generation,
            turn_nonce: state.turn_nonce.clone(),
            terminal_delivery_committed: state.terminal_delivery_committed,
        }
    }

    /// #5981 — same allocation, advanced row. All seven birth axes (provider,
    /// channel, owner, anchor, nonce, generation, start instant) must be
    /// byte-identical; only fields a live turn can legitimately learn are
    /// allowed to differ. `turn_start_offset` is deliberately not one of them:
    /// the #3041 same-second tiebreak stays on the full-pin `==` that callers
    /// pair this with. Callers use this before carrying a witness forward, so a
    /// successor episode can never be adopted under the previous allocation's
    /// proof.
    pub(in crate::services::discord) fn is_same_episode_as(&self, other: &Self) -> bool {
        self.provider == other.provider
            && self.channel_id == other.channel_id
            && self.request_owner_user_id == other.request_owner_user_id
            && self.user_msg_id == other.user_msg_id
            && self.turn_nonce == other.turn_nonce
            && self.born_generation == other.born_generation
            && self.started_at == other.started_at
    }

    pub(in crate::services::discord) fn matches_state(&self, state: &InflightTurnState) -> bool {
        *self == Self::from_state(state)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum InflightEpisodeLockError {
    Missing,
    Mismatch,
    Io,
}

/// Keeps the canonical inflight advisory lock held while a synchronous watcher claim
/// and spawn handoff is performed for the exact adopted episode.
pub(in crate::services::discord) struct LockedInflightEpisode {
    _lock: super::store::InflightStateFileLock,
    root: std::path::PathBuf,
    path: std::path::PathBuf,
    state: InflightTurnState,
}

impl LockedInflightEpisode {
    pub(in crate::services::discord) fn state(&self) -> &InflightTurnState {
        &self.state
    }

    pub(in crate::services::discord::inflight) fn new(
        lock: super::store::InflightStateFileLock,
        root: std::path::PathBuf,
        path: std::path::PathBuf,
        state: InflightTurnState,
    ) -> Self {
        Self {
            _lock: lock,
            root,
            path,
            state,
        }
    }

    pub(in crate::services::discord) fn bind_synthetic_anchor_under_guard(
        &mut self,
    ) -> GuardedSaveOutcome {
        if self.state.user_msg_id == 0
            || self.state.current_msg_id != 0
            || self.state.injected_prompt_message_id != Some(self.state.user_msg_id)
            || self.state.effective_relay_owner_kind() != RelayOwnerKind::None
            || self.state.restart_mode.is_some()
            || self.state.rebind_origin
        {
            return GuardedSaveOutcome::AuthorityPinned;
        }
        let mut updated = self.state.clone();
        updated.current_msg_id = updated.user_msg_id;
        match super::store::persist_under_lock_with_snapshot(
            &self.root,
            &self.path,
            &updated,
            "synthetic_bridge_anchor_handoff",
        ) {
            Ok(Some(saved)) => {
                self.state = saved;
                GuardedSaveOutcome::Saved
            }
            _ => GuardedSaveOutcome::IoError,
        }
    }

    /// Persists `updated` and re-reads the row under the same lock, so `Saved` means the
    /// durable row is exactly this write.
    pub(in crate::services::discord) fn persist_verified_under_guard(
        &mut self,
        updated: &InflightTurnState,
        caller: &'static str,
    ) -> GuardedSaveOutcome {
        let written =
            super::store::persist_under_lock_with_snapshot(&self.root, &self.path, updated, caller);
        self.adopt_reread_write(written)
    }

    fn adopt_reread_write(
        &mut self,
        written: Result<Option<InflightTurnState>, String>,
    ) -> GuardedSaveOutcome {
        let saved = match written {
            Ok(Some(saved)) => saved,
            Ok(None) => return GuardedSaveOutcome::AuthorityPinned,
            Err(_) => return GuardedSaveOutcome::IoError,
        };
        match load_inflight_state_unlocked(&self.path) {
            Some(durable) if durable.save_generation == saved.save_generation => {
                self.state = durable;
                GuardedSaveOutcome::Saved
            }
            _ => GuardedSaveOutcome::IoError,
        }
    }

    /// Writes a coordinate-group change under the held lock and adopts the re-read durable row,
    /// so the caller rebuilds its pin from what is actually persisted. No second flock is taken.
    #[cfg(any(test, feature = "test-support"))]
    pub(in crate::services::discord) fn persist_coordinate_change_under_guard(
        &mut self,
        updated: &InflightTurnState,
        source_rebase: bool,
        caller: &'static str,
    ) -> GuardedSaveOutcome {
        let written = super::store::persist_coordinate_change_under_lock(
            &self.root,
            &self.path,
            updated,
            caller,
            source_rebase,
        );
        self.adopt_reread_write(written)
    }

    pub(in crate::services::discord) fn mark_readopted_under_guard(
        &mut self,
    ) -> GuardedSaveOutcome {
        if self.state.rebind_origin {
            return GuardedSaveOutcome::AuthorityPinned;
        }
        persist_readopted_under_lock(
            &self.root,
            &self.path,
            &mut self.state,
            "src/services/discord/inflight/episode_guard.rs:mark_readopted_under_guard",
        )
        .map_or(GuardedSaveOutcome::IoError, |()| GuardedSaveOutcome::Saved)
    }
}

/// Atomically adopt one exact episode and retain the same canonical advisory lock.
/// No reader or replacement writer can observe the adoption without ordering
/// after the full watcher handoff protected by the returned guard.
pub(in crate::services::discord) fn adopt_and_lock_inflight_episode(
    state: &InflightTurnState,
    expected_identity: &InflightTurnIdentity,
    expected_episode: &InflightEpisodePin,
    expected_turn_start_offset: Option<u64>,
    expected_last_offset_for_rebase: Option<u64>,
) -> Result<LockedInflightEpisode, GuardedSaveOutcome> {
    let Some(root) = inflight_runtime_root() else {
        return Err(GuardedSaveOutcome::IoError);
    };
    let (lock, state) = super::save_store::identity_gate::lock_and_save_existing_inflight_rebind_adoption_impl_in_root(
        &root,
        state,
        expected_identity,
        Some(expected_episode),
        expected_turn_start_offset,
        expected_last_offset_for_rebase,
    )?;
    let provider = state.provider_kind().ok_or(GuardedSaveOutcome::IoError)?;
    let path = inflight_state_path(&root, &provider, state.channel_id);
    Ok(LockedInflightEpisode::new(lock, root, path, state))
}

pub(in crate::services::discord) fn lock_inflight_episode(
    provider: &ProviderKind,
    channel_id: u64,
    expected: &InflightEpisodePin,
) -> Result<LockedInflightEpisode, InflightEpisodeLockError> {
    let root = inflight_runtime_root().ok_or(InflightEpisodeLockError::Missing)?;
    lock_inflight_episode_in_root(&root, provider, channel_id, expected)
}

/// Locks the row of the same seven birth axes; progress the live turn already persisted
/// (session, output path, relay owner) does not refuse it.
pub(in crate::services::discord) fn lock_inflight_birth_episode(
    provider: &ProviderKind,
    channel_id: u64,
    expected: &InflightEpisodePin,
) -> Result<LockedInflightEpisode, InflightEpisodeLockError> {
    let root = inflight_runtime_root().ok_or(InflightEpisodeLockError::Missing)?;
    let path = inflight_state_path(&root, provider, channel_id);
    let lock = lock_inflight_state_path(&path).map_err(|_| InflightEpisodeLockError::Io)?;
    let state = load_inflight_state_unlocked(&path).ok_or(InflightEpisodeLockError::Missing)?;
    if !expected.is_same_episode_as(&InflightEpisodePin::from_state(&state)) {
        return Err(InflightEpisodeLockError::Mismatch);
    }
    Ok(LockedInflightEpisode::new(lock, root, path, state))
}

pub(in crate::services::discord::inflight) fn lock_inflight_episode_in_root(
    root: &std::path::Path,
    provider: &ProviderKind,
    channel_id: u64,
    expected: &InflightEpisodePin,
) -> Result<LockedInflightEpisode, InflightEpisodeLockError> {
    let path = inflight_state_path(root, provider, channel_id);
    let lock = lock_inflight_state_path(&path).map_err(|_| InflightEpisodeLockError::Io)?;
    let state = load_inflight_state_unlocked(&path).ok_or(InflightEpisodeLockError::Missing)?;
    if !expected.matches_state(&state) {
        return Err(InflightEpisodeLockError::Mismatch);
    }
    Ok(LockedInflightEpisode {
        _lock: lock,
        root: root.to_path_buf(),
        path,
        state,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_episode_readoption_consumes_marker_before_completion_clear() {
        let root = tempfile::tempdir().expect("runtime root");
        let provider = ProviderKind::Claude;
        let mut state = InflightTurnState::new(
            provider.clone(),
            4_805_904,
            None,
            7,
            4_805_914,
            4_805_915,
            "episode readoption".to_string(),
            None,
            Some("tmux-4805-episode".to_string()),
            None,
            None,
            0,
        );
        state.readopted_from_inflight = true;
        state.set_restart_mode(InflightRestartMode::DrainRestart);
        super::super::save_store::save_inflight_state_in_root(root.path(), &state).unwrap();
        let pin = InflightEpisodePin::from_state(&state);

        let mut guard =
            lock_inflight_episode_in_root(root.path(), &provider, state.channel_id, &pin)
                .expect("exact episode guard");
        assert_eq!(
            guard.mark_readopted_under_guard(),
            GuardedSaveOutcome::Saved
        );
        assert_eq!(guard.state().restart_mode, None);
        drop(guard);

        assert_eq!(
            super::super::clear_store::clear_inflight_state_if_matches_in_root(
                root.path(),
                &provider,
                state.channel_id,
                state.user_msg_id,
            ),
            GuardedClearOutcome::Cleared,
            "completion clear ordered after the episode guard must not see PlannedRestartSkipped"
        );
    }

    fn birth_pin_5981() -> InflightEpisodePin {
        let state = InflightTurnState::new(
            ProviderKind::Claude,
            5_981_501,
            None,
            7,
            5_981_511,
            5_981_512,
            "is_same_episode_as axis pin".to_string(),
            None,
            Some("tmux-5981-axis".to_string()),
            None,
            None,
            0,
        );
        let mut pin = InflightEpisodePin::from_state(&state);
        pin.turn_nonce = Some("nonce-5981-base".to_string());
        pin
    }

    #[test]
    fn is_same_episode_as_accepts_an_advanced_row_of_the_same_allocation() {
        let before = birth_pin_5981();
        let mut advanced = before.clone();
        advanced.channel_name = Some("learned-name".to_string());
        advanced.current_msg_id += 1;
        advanced.finalizer_turn_id += 1;
        advanced.tmux_session_name = Some("tmux-5981-learned".to_string());
        advanced.session_id = Some("native-session-5981".to_string());
        advanced.output_path = Some("/tmp/5981/out.jsonl".to_string());
        advanced.input_fifo_path = Some("/tmp/5981/in.fifo".to_string());
        advanced.runtime_kind =
            Some(crate::services::agent_protocol::RuntimeHandoffKind::LegacyTmuxWrapper);
        advanced.relay_owner_kind = RelayOwnerKind::Watcher;
        advanced.turn_start_offset = Some(4_096);
        advanced.terminal_delivery_committed = true;
        assert_ne!(
            before, advanced,
            "the advanced row must differ on the non-axis fields"
        );
        assert!(
            before.is_same_episode_as(&advanced),
            "branch true: all seven birth axes equal must accept despite non-axis drift"
        );
    }

    #[test]
    fn is_same_episode_as_refuses_a_foreign_provider() {
        let before = birth_pin_5981();
        let mut other = before.clone();
        other.provider = ProviderKind::Codex.as_str().to_string();
        assert_ne!(before.provider, other.provider);
        assert!(
            !before.is_same_episode_as(&other),
            "branch 1/7 provider: a pin differing only in provider must be refused"
        );
    }

    #[test]
    fn is_same_episode_as_refuses_a_foreign_channel_id() {
        let before = birth_pin_5981();
        let mut other = before.clone();
        other.channel_id += 1;
        assert!(
            !before.is_same_episode_as(&other),
            "branch 2/7 channel_id: a pin differing only in channel_id must be refused"
        );
    }

    #[test]
    fn is_same_episode_as_refuses_a_foreign_request_owner_user_id() {
        let before = birth_pin_5981();
        let mut other = before.clone();
        other.request_owner_user_id += 1;
        assert!(
            !before.is_same_episode_as(&other),
            "branch 3/7 request_owner_user_id: a pin differing only in owner must be refused"
        );
    }

    #[test]
    fn is_same_episode_as_refuses_a_foreign_user_msg_id() {
        let before = birth_pin_5981();
        let mut other = before.clone();
        other.user_msg_id += 1;
        assert!(
            !before.is_same_episode_as(&other),
            "branch 4/7 user_msg_id: a pin differing only in anchor must be refused"
        );
    }

    #[test]
    fn is_same_episode_as_refuses_a_foreign_turn_nonce() {
        let before = birth_pin_5981();
        let mut other = before.clone();
        other.turn_nonce = Some("nonce-5981-successor".to_string());
        assert_ne!(before.turn_nonce, other.turn_nonce);
        assert!(
            !before.is_same_episode_as(&other),
            "branch 5/7 turn_nonce: a pin differing only in nonce must be refused"
        );
    }

    #[test]
    fn is_same_episode_as_refuses_a_foreign_born_generation() {
        let before = birth_pin_5981();
        let mut other = before.clone();
        other.born_generation += 1;
        assert!(
            !before.is_same_episode_as(&other),
            "branch 6/7 born_generation: a pin differing only in generation must be refused"
        );
    }

    #[test]
    fn is_same_episode_as_refuses_a_foreign_started_at() {
        let before = birth_pin_5981();
        let mut other = before.clone();
        other.started_at = format!("{}-successor", before.started_at);
        assert_ne!(before.started_at, other.started_at);
        assert!(
            !before.is_same_episode_as(&other),
            "branch 7/7 started_at: a pin differing only in start instant must be refused"
        );
    }
}
