use crate::domain::provider_error::is_provider_outage;
use crate::services::discord::{
    SharedData,
    inflight::{InflightTurnIdentity, InflightTurnState},
};
use crate::services::provider::ProviderKind;
use poise::serenity_prelude::ChannelId;

pub(super) fn on_error(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    expected: &InflightTurnIdentity,
    inflight: &InflightTurnState,
    allow_profile_retry: bool,
    any_tool_used: bool,
    partial_response: &str,
    message: &str,
    stderr: &str,
) -> bool {
    !before_start_recovery_blocked(provider, channel, &shared.token_hash, expected, inflight)
        && allow_profile_retry
        && try_profile_retry(
            provider,
            channel,
            expected,
            inflight,
            any_tool_used,
            partial_response,
            message,
            stderr,
        )
}

/// Retry only an anchored, unprocessed request. A tool may have committed an
/// external effect even when the provider subsequently reports a limit error.
pub(super) fn profile_retry_eligible(
    request: u64,
    any_tool_used: bool,
    partial_response: &str,
    message: &str,
    stderr: &str,
) -> bool {
    request != 0
        && !any_tool_used
        && partial_response.trim().is_empty()
        && (is_provider_outage(message) || is_provider_outage(stderr))
}

pub(super) fn try_profile_retry(
    provider: &ProviderKind,
    channel: ChannelId,
    expected: &InflightTurnIdentity,
    inflight: &InflightTurnState,
    any_tool_used: bool,
    partial_response: &str,
    message: &str,
    stderr: &str,
) -> bool {
    if inflight.turn_source != crate::services::discord::inflight::TurnSource::Managed
        || !profile_retry_eligible(
            inflight.user_msg_id,
            any_tool_used || inflight.any_tool_used,
            partial_response,
            message,
            stderr,
        )
        || !crate::services::discord::inflight::load_inflight_state_read_only(
            provider,
            channel.get(),
        )
        .is_some_and(|current| {
            expected.matches_state(&current)
                && current.owned_by_turn_nonce(inflight.turn_nonce.as_deref())
        })
    {
        return false;
    }
    match crate::services::discord::org_schema::advance_auth_profile(
        provider,
        channel.get(),
        inflight.user_msg_id,
    ) {
        Ok(Some((from, to))) => {
            tracing::info!(provider = provider.as_str(), channel_id = channel.get(), from_profile = %from, to_profile = %to, "retrying unprocessed request with another auth profile");
            true
        }
        Ok(None) => false,
        Err(error) => {
            tracing::warn!(channel_id = channel.get(), %error, "profile fallback unavailable");
            false
        }
    }
}

#[cfg(test)]
mod profile_tests {
    use super::profile_retry_eligible;

    #[test]
    fn only_unprocessed_anchored_classified_failures_are_replayed() {
        for error in [
            "HTTP 429",
            "quota exhausted",
            "provider produced no output for 180 seconds",
            "tmux session dead",
        ] {
            assert!(profile_retry_eligible(12, false, "", error, ""));
            assert!(!profile_retry_eligible(12, true, "", error, ""));
            assert!(!profile_retry_eligible(
                12,
                false,
                "partial answer",
                error,
                ""
            ));
            assert!(!profile_retry_eligible(0, false, "", error, ""));
        }
        for error in [
            "usage fetch failed",
            "permission denied",
            "user cancelled",
            "invalid configuration",
        ] {
            assert!(!profile_retry_eligible(12, false, "", error, ""));
        }
        assert!(profile_retry_eligible(
            12,
            false,
            "",
            "provider failed",
            "RESOURCE_EXHAUSTED"
        ));
    }
}

fn before_start_recovery_blocked(
    provider: &ProviderKind,
    channel: ChannelId,
    token_hash: &str,
    expected: &InflightTurnIdentity,
    inflight: &InflightTurnState,
) -> bool {
    use crate::services::provider::cancel_token_claude_interrupt::{
        herdr_stop_settlement_available, herdr_turn,
    };
    if !herdr_stop_settlement_available() {
        return false;
    }
    let Some((logical, nonce)) = inflight
        .tmux_session_name
        .as_deref()
        .zip(inflight.turn_nonce.as_deref())
    else {
        return false;
    };
    let Some(state) = herdr_turn(logical, nonce) else {
        return crate::services::provider::cancel_token_claude_interrupt::herdr_turn_indexed(
            logical, nonce,
        );
    };
    if state.owner.discord_token_hash != token_hash
        || state.owner.provider != provider.as_str()
        || state.owner.channel_id != channel.get().to_string()
        || !expected.matches_state(inflight)
        || !crate::services::discord::inflight::load_inflight_state_read_only(
            provider,
            channel.get(),
        )
        .is_some_and(|row| {
            expected.matches_state(&row)
                && row.turn_nonce == inflight.turn_nonce
                && row.provider == inflight.provider
                && row.born_generation == inflight.born_generation
        })
    {
        return true;
    }
    state.user_stop.load(std::sync::atomic::Ordering::Acquire)
        || state.closed_probe().unwrap_or(true)
}

#[cfg(test)]
#[cfg(unix)]
mod coldstop_recovery_tests {
    use super::*;
    use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
    use crate::services::provider::CancelToken;
    use crate::services::provider::cancel_token_claude_interrupt::HERDR_SETTLEMENT_OVERRIDE;
    use std::sync::atomic::Ordering;
    #[tokio::test(flavor = "current_thread")]
    async fn coldstop_on_error_blocks_profile_retry_before_any_recovery() {
        let root = tempfile::tempdir().unwrap();
        let _env = crate::config::set_agentdesk_root_for_test(root.path());
        let shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
        let provider = shared.provider.clone();
        let actor = CancelToken::new();
        let channel = ChannelId::new(913);
        let logical = "AgentDesk-cold-recovery";
        let owner = HostedOwner {
            provider: provider.as_str().into(),
            discord_token_hash: shared.token_hash.clone(),
            channel_id: "913".into(),
            logical_key: logical.into(),
            owner_node: "node".into(),
            runtime_root: "root".into(),
        };
        let state = actor.prepare_herdr_interrupt(provider.clone(), &owner);
        let mut row = InflightTurnState::new(
            provider.clone(),
            channel.get(),
            None,
            1,
            913,
            0,
            "cold".into(),
            None,
            Some(logical.into()),
            None,
            None,
            0,
        );
        row.turn_nonce = actor.turn_nonce().map(str::to_owned);
        crate::services::discord::inflight::save_inflight_state(&row).unwrap();
        let expected = InflightTurnIdentity::from_state(&row);
        assert!(!before_start_recovery_blocked(
            &provider,
            channel,
            &shared.token_hash,
            &expected,
            &row
        ));
        state.user_stop.store(true, Ordering::Release);
        assert!(before_start_recovery_blocked(
            &provider,
            channel,
            &shared.token_hash,
            &expected,
            &row
        ));
        let before = serde_json::to_vec(
            &crate::services::discord::inflight::load_inflight_state_read_only(
                &provider,
                channel.get(),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(!on_error(
            &shared,
            &provider,
            channel,
            &expected,
            &row,
            true,
            false,
            "",
            "quota exhausted",
            ""
        ));
        assert_eq!(
            before,
            serde_json::to_vec(
                &crate::services::discord::inflight::load_inflight_state_read_only(
                    &provider,
                    channel.get()
                )
                .unwrap()
            )
            .unwrap()
        );
        HERDR_SETTLEMENT_OVERRIDE.set(false);
        assert!(!before_start_recovery_blocked(
            &provider,
            channel,
            &shared.token_hash,
            &expected,
            &row
        ));
        HERDR_SETTLEMENT_OVERRIDE.set(true);
        let mut missing = row.clone();
        missing.turn_nonce = Some("missing".into());
        assert!(!before_start_recovery_blocked(
            &provider,
            channel,
            &shared.token_hash,
            &expected,
            &missing
        ));
        state.user_stop.store(false, Ordering::Release);
        let lock = state.submission.lock().unwrap();
        assert!(before_start_recovery_blocked(
            &provider,
            channel,
            &shared.token_hash,
            &expected,
            &row
        ));
        drop(lock);
        // Two live turns sharing the row's exact index name no state; the guard fails closed.
        let twin = CancelToken::from_persisted_turn_nonce(row.turn_nonce.clone());
        let twin_state = twin.prepare_herdr_interrupt(provider.clone(), &owner);
        assert!(before_start_recovery_blocked(
            &provider,
            channel,
            &shared.token_hash,
            &expected,
            &row
        ));
        drop((twin_state, twin));
        assert!(!before_start_recovery_blocked(
            &provider,
            channel,
            &shared.token_hash,
            &expected,
            &row
        ));
    }
    fn cold_row(shared: &SharedData, channel: u64) -> (CancelToken, InflightTurnState) {
        let actor = CancelToken::new();
        let logical = format!("AgentDesk-recovery-{channel}");
        let owner = HostedOwner {
            provider: shared.provider.as_str().into(),
            discord_token_hash: shared.token_hash.clone(),
            channel_id: channel.to_string(),
            logical_key: logical.clone(),
            owner_node: "node".into(),
            runtime_root: "root".into(),
        };
        actor.prepare_herdr_interrupt(shared.provider.clone(), &owner);
        let mut row = InflightTurnState::new(
            shared.provider.clone(),
            channel,
            None,
            1,
            channel,
            0,
            "request".into(),
            None,
            Some(logical),
            None,
            None,
            0,
        );
        row.turn_nonce = actor.turn_nonce().map(str::to_owned);
        crate::services::discord::inflight::save_inflight_state(&row).unwrap();
        (actor, row)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn coldstop_real_profile_retry_positive_stop_and_off() {
        use crate::services::provider_auth_profile::fallback::select_for_launch;
        let root = tempfile::tempdir().unwrap();
        let _env = crate::config::set_agentdesk_root_for_test(root.path());
        let provider = crate::services::discord::make_shared_data_for_tests_with_storage(None)
            .provider
            .clone();
        // The global home is the fallback: a named primary fails over to it with no profile home.
        let schema = format!(
            "version: 1\nagents: {{}}\nprovider_auth_fallbacks:\n  {}:\n    priority: [default]\n    include_remaining: false\n",
            provider.as_str()
        );
        let path = crate::services::discord::runtime_store::org_schema_path().unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, schema).unwrap();
        for (stop, enabled, channel) in [(false, true, 917), (true, true, 918), (true, false, 919)]
        {
            HERDR_SETTLEMENT_OVERRIDE.set(enabled);
            let shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
            let (actor, row) = cold_row(&shared, channel);
            actor
                .herdr_interrupt_state()
                .unwrap()
                .user_stop
                .store(stop, Ordering::Release);
            let primary = format!("coldstop-primary-{channel}");
            let candidates = [primary.clone(), "default".to_owned()];
            assert_eq!(
                select_for_launch(&shared.provider, channel, &candidates, |_| true),
                Some(primary.clone())
            );
            let identity = InflightTurnIdentity::from_state(&row);
            let retried = on_error(
                &shared,
                &shared.provider,
                ChannelId::new(channel),
                &identity,
                &row,
                true,
                false,
                "",
                "quota exhausted",
                "",
            );
            assert_eq!(retried, !stop || !enabled, "actual profile transition");
            assert_eq!(
                select_for_launch(&shared.provider, channel, &candidates, |_| true),
                Some(if retried {
                    "default".to_owned()
                } else {
                    primary
                })
            );
        }
        HERDR_SETTLEMENT_OVERRIDE.set(true);
    }
}
