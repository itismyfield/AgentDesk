//! Live turn-authority identity used by Claude compact steering.

use super::inflight::{InflightTurnState, TurnSource, load_inflight_state_read_only_result};
use crate::services::claude_compact_trigger::CompactTurnIdentity;
use crate::services::provider::ProviderKind;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedCompactTurnIdentity {
    channel_id: u64,
    user_msg_id: u64,
    started_at: String,
    tmux_session_name: String,
    turn_start_offset: Option<u64>,
    target: Option<(i64, crate::services::session_host::HerdrTarget)>,
}

/// #4667: turn sources eligible for auto-compact identity capture/injection.
/// `Managed` is the AgentDesk-launched path; `ExternalInput`/`ExternalAdopted`
/// are interactive Discord-bound sessions (tty / adopted) that #4652 wrongly
/// gated out. `MonitorTriggered` stays excluded (synthetic auto-turn).
pub fn compact_eligible_turn_source(source: TurnSource) -> bool {
    matches!(
        source,
        TurnSource::Managed | TurnSource::ExternalInput | TurnSource::ExternalAdopted
    )
}

impl ManagedCompactTurnIdentity {
    pub(in crate::services::discord) fn capture(state: &InflightTurnState) -> Option<Self> {
        let tmux_session_name = state
            .tmux_session_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())?;
        // #4667: auto-compact must reach interactive Discord sessions too.
        // #4652 restricted capture to `Managed` turns, which silently gated
        // out `ExternalInput`/`ExternalAdopted` (interactive tty / adopted)
        // sessions and killed their auto-compact. Relax to those three
        // sources; identity-field matching below still pins injection to the
        // exact live turn.
        compact_eligible_turn_source(state.turn_source).then(|| Self {
            channel_id: state.channel_id,
            user_msg_id: state.user_msg_id,
            started_at: state.started_at.clone(),
            tmux_session_name: tmux_session_name.to_string(),
            turn_start_offset: state.turn_start_offset,
            target: None,
        })
    }

    pub(super) async fn capture_hosted(
        state: &InflightTurnState,
        pool: Option<&sqlx::PgPool>,
        token_hash: &str,
    ) -> Option<Self> {
        use crate::db::dispatched_session_canonical_identity::{
            CanonicalSessionIdentity, SessionIdentityKind,
        };
        use crate::db::dispatched_sessions::hosted_execution::{
            HostedLookup, HostedLookupKey, HostedRecord, HostedState, load_hosted_execution_pg,
        };

        let mut identity = Self::capture(state)?;
        let pool = pool?;
        let row_id = state.hosted_record_id?;
        let nonce = state.hosted_execution_nonce.as_deref()?;
        let channel = state.channel_id.to_string();
        let HostedLookup::Found(row) = load_hosted_execution_pg(
            pool,
            HostedLookupKey::Canonical {
                provider: "claude",
                identity: CanonicalSessionIdentity {
                    kind: SessionIdentityKind::DiscordChannel,
                    discord_token_hash: token_hash,
                    channel_id: &channel,
                },
            },
        )
        .await
        else {
            return None;
        };
        if row.session_id() != row_id {
            return None;
        }
        let HostedRecord::Known(record) = row.record else {
            return None;
        };
        if record.state != HostedState::Bound
            || record.owner.logical_key != identity.tmux_session_name
            || record.execution_nonce != nonce
        {
            return None;
        }
        identity.target = Some((
            row_id,
            crate::services::session_host::herdr_endpoints().target(&record)?,
        ));
        Some(identity)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn test_fixture(channel_id: u64, tmux_session_name: &str) -> Self {
        Self {
            channel_id,
            user_msg_id: 9001,
            started_at: "2026-07-19 00:00:00".to_string(),
            tmux_session_name: tmux_session_name.to_string(),
            turn_start_offset: Some(42),
            target: None,
        }
    }
}

impl CompactTurnIdentity for ManagedCompactTurnIdentity {
    fn channel_id(&self) -> u64 {
        self.channel_id
    }

    fn tmux_session_name(&self) -> &str {
        &self.tmux_session_name
    }

    fn pending_turn_matches(&self) -> Result<bool, String> {
        pending_managed_turn_matches(self)
    }

    fn herdr_target(&self) -> Option<crate::services::claude_tui::host_input::CompactPane> {
        self.target
            .as_ref()
            .map(|(_, target)| crate::services::claude_tui::host_input::CompactPane(target.clone()))
    }
}

/// A captured eligible turn can finish before compact; a successor or failed read cannot approve it.
pub(in crate::services) fn pending_managed_turn_matches(
    expected: &ManagedCompactTurnIdentity,
) -> Result<bool, String> {
    load_inflight_state_read_only_result(&ProviderKind::Claude, expected.channel_id)
        .map(|state| state.is_none_or(|state| managed_turn_matches_state(expected, &state)))
}

fn managed_turn_matches_state(
    expected: &ManagedCompactTurnIdentity,
    state: &InflightTurnState,
) -> bool {
    compact_eligible_turn_source(state.turn_source)
        && state.channel_id == expected.channel_id
        && state.user_msg_id == expected.user_msg_id
        && state.started_at == expected.started_at
        && state.tmux_session_name.as_deref() == Some(expected.tmux_session_name.as_str())
        && state.turn_start_offset == expected.turn_start_offset
        && expected.target.as_ref().is_none_or(|(id, target)| {
            state.hosted_record_id == Some(*id)
                && state.hosted_execution_nonce.as_deref() == Some(target.execution_nonce())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::discord::inflight::InflightTurnState;
    use crate::services::provider::ProviderKind;

    fn state_with_source(source: TurnSource) -> InflightTurnState {
        let mut state = InflightTurnState::new(
            ProviderKind::Claude,
            4667,
            Some("adk-cc".to_string()),
            7,
            9001,
            9002,
            "hi".to_string(),
            Some("session-4667".to_string()),
            Some("AgentDesk-claude-adk-cc".to_string()),
            Some("/tmp/out.jsonl".to_string()),
            None,
            42,
        );
        state.turn_source = source;
        state
    }

    /// #4667 mutation-proof: interactive external turns must be compact-eligible.
    /// Restoring the #4652 `Managed`-only gate makes the `ExternalInput`/
    /// `ExternalAdopted` iterations of this test FAIL — `capture()` returns
    /// `None` and `managed_turn_matches_state()` returns `false` for them.
    #[test]
    fn external_interactive_turns_are_compact_eligible() {
        for source in [
            TurnSource::Managed,
            TurnSource::ExternalInput,
            TurnSource::ExternalAdopted,
        ] {
            let state = state_with_source(source);
            let identity = ManagedCompactTurnIdentity::capture(&state)
                .unwrap_or_else(|| panic!("capture() must return Some for {source:?}"));
            assert!(
                managed_turn_matches_state(&identity, &state),
                "live turn match must hold for {source:?}"
            );
        }
    }

    /// `MonitorTriggered` (synthetic auto-turn) stays outside compact scope.
    #[test]
    fn monitor_triggered_turn_stays_gated() {
        let state = state_with_source(TurnSource::MonitorTriggered);
        assert!(
            ManagedCompactTurnIdentity::capture(&state).is_none(),
            "MonitorTriggered turns must not capture a compact identity"
        );
    }
    #[test]
    fn pending_authority_distinguishes_completed_absence_error_and_a_successor() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let mut state = state_with_source(TurnSource::Managed);
        let identity = ManagedCompactTurnIdentity::capture(&state).unwrap();
        let root = super::super::inflight::inflight_runtime_root().unwrap();
        let path = super::super::inflight::inflight_state_path(
            &root,
            &ProviderKind::Claude,
            state.channel_id,
        );
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        assert_eq!(pending_managed_turn_matches(&identity), Ok(true));
        std::fs::write(&path, "invalid json").unwrap();
        assert!(pending_managed_turn_matches(&identity).is_err());
        std::fs::write(&path, serde_json::to_string(&state).unwrap()).unwrap();
        assert_eq!(pending_managed_turn_matches(&identity), Ok(true));
        state.user_msg_id += 1;
        std::fs::write(&path, serde_json::to_string(&state).unwrap()).unwrap();
        assert_eq!(pending_managed_turn_matches(&identity), Ok(false));
    }
}
