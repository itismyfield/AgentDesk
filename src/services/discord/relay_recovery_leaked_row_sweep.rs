use std::collections::HashSet;

use super::super::{inflight, tui_direct_pending_start};
use super::HealthRegistry;
use crate::services::provider::ProviderKind;

fn leaked_row_sweep_candidate(state: &inflight::InflightTurnState) -> Option<(&str, u64)> {
    let tmux_session = state
        .tmux_session_name
        .as_deref()
        .map(str::trim)
        .filter(|session| !session.is_empty())?;
    (state.channel_id != 0).then_some((tmux_session, state.channel_id))
}

async fn recover_candidate(
    registry: &HealthRegistry,
    provider: &ProviderKind,
    state: &inflight::InflightTurnState,
) -> bool {
    let Some((tmux_session, channel_id)) = leaked_row_sweep_candidate(state) else {
        return false;
    };
    let channel = poise::serenity_prelude::ChannelId::new(channel_id);
    let Some(shared) = registry
        .shared_for_provider_on_channel(provider, channel)
        .await
    else {
        return false;
    };

    #[cfg(test)]
    tui_direct_pending_start::pause_retirement_recheck_for_tests(
        "leaked_row_after_runtime",
        channel_id,
    )
    .await;

    let record = tui_direct_pending_start::TuiDirectPendingStart {
        provider: provider.as_str().to_string(),
        channel_id,
        tmux_session_name: tmux_session.to_string(),
        prompt_text: String::new(),
        // A sweep has no synthetic anchor. MAX cannot equal a real Discord id,
        // so the existing foreign-row gate evaluates the durable row itself.
        anchor_message_id: u64::MAX,
        lease_relay_owner: String::new(),
        lease_runtime_kind: None,
        lease_turn_id: None,
        lease_session_key: None,
        generation: shared.restart.current_generation,
        created_at_ms: 0,
        observed_at_ms: 0,
        state: tui_direct_pending_start::PendingStartState::Waiting,
        attempt_count: 0,
        captured_source: None,
        native_turn_id: None,
        hosted_source: None,
        hosted_source_checked: false,
    };
    let recovery =
        tui_direct_pending_start::demote_leaked_foreign_inflight_if_current(&shared, &record).await;
    // A recovery that removed the row itself, releasing no token, resumes what that row held.
    if recovery.resumes() {
        let notice = super::super::queue_io::input_owner::closed::closed;
        notice(&shared, provider, channel, "leaked_row_sweep");
    }
    recovery.cleared
}

pub(in crate::services::discord) async fn sweep_leaked_inflight_rows(
    registry: &HealthRegistry,
    provider: &ProviderKind,
) -> usize {
    let states = inflight::load_inflight_states_for_sweep(provider);
    let mut seen = HashSet::new();
    let mut applied = 0;
    for (state, _) in states {
        if !seen.insert(state.channel_id) {
            continue;
        }
        if recover_candidate(registry, provider, &state).await {
            applied += 1;
        }
    }
    applied
}

#[cfg(all(test, unix))]
#[path = "relay_recovery_leaked_row_sweep/resume_tests.rs"]
mod resume_tests;

#[cfg(test)]
mod tests {
    use super::leaked_row_sweep_candidate;
    use crate::services::discord::inflight::InflightTurnState;
    use crate::services::provider::ProviderKind;

    fn state(channel_id: u64, tmux_session: Option<&str>) -> InflightTurnState {
        InflightTurnState::new(
            ProviderKind::Claude,
            channel_id,
            None,
            1,
            2,
            3,
            "prompt".to_string(),
            None,
            tmux_session.map(str::to_string),
            Some("/tmp/output.jsonl".to_string()),
            None,
            0,
        )
    }

    #[test]
    fn discord_row_is_sweep_candidate_without_pending_start() {
        let state = state(4_042_001, Some("AgentDesk-claude-discord"));
        assert_eq!(
            leaked_row_sweep_candidate(&state),
            Some(("AgentDesk-claude-discord", 4_042_001))
        );
    }

    #[test]
    fn sweep_rejects_rows_without_channel_or_tmux_identity() {
        assert!(leaked_row_sweep_candidate(&state(0, Some("tmux"))).is_none());
        assert!(leaked_row_sweep_candidate(&state(4_042_002, None)).is_none());
        assert!(leaked_row_sweep_candidate(&state(4_042_003, Some("  "))).is_none());
    }

    /// The Legacy leaked-row sweep keeps the writing loader and its compatibility backfill.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn legacy_channel_leaked_row_is_loaded_for_recovery() {
        use crate::config::TestEnvVarGuard;
        use crate::services::discord::health::test_support::fingerprint;
        use crate::services::discord::test_fixtures::seed_backfill_row;
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let temp = tempfile::tempdir().unwrap();
        let _env =
            TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_ROOT_DIR", temp.path());
        let registry = super::HealthRegistry::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        registry
            .register("claude".to_string(), shared.clone())
            .await;
        let legacy = 6_325_411_002u64;
        let rows: Vec<_> = [legacy]
            .into_iter()
            .map(|channel| seed_backfill_row(&state(channel, Some("AgentDesk-claude-n4a-leak"))))
            .collect();
        let before: Vec<_> = rows.iter().map(|row| fingerprint(row)).collect();

        super::sweep_leaked_inflight_rows(&registry, &ProviderKind::Claude).await;

        assert_ne!(
            fingerprint(&rows[0]),
            before[0],
            "the Legacy row is loaded for recovery"
        );
    }
}
