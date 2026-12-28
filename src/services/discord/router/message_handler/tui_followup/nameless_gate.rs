use super::*;
use crate::services::turn_host::{ExecutionMode, TurnHost, for_observation_in_mode};

pub(in crate::services::discord) async fn hosted_tui_promote_readiness_blocked(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: crate::domain::ids::ChannelId,
) -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(busy) = *HOSTED_TUI_PROMOTE_BUSY_HOOK_FOR_TESTS
        .lock()
        .expect("hosted tui promote busy hook lock")
    {
        return busy;
    }

    use crate::services::session_host::host_decision::{HostDecision, host_decision};
    match host_decision(
        shared.pg_pool.as_ref(),
        Some(&shared.token_hash),
        Some(provider),
        channel_id.get(),
    )
    .await
    {
        HostDecision::Hosted { .. } => false,
        HostDecision::Hold(_) => true,
        HostDecision::Unconfigured => {
            let key = crate::services::discord::adk_session::turn_session_key(
                shared, channel_id, provider,
            )
            .await;
            let mode = ExecutionMode::for_channel(provider, channel_id.get());
            matches!(
                for_observation_in_mode(
                    shared.pg_pool.as_ref(),
                    provider,
                    channel_id.get(),
                    key.as_deref(),
                    mode
                )
                .await,
                TurnHost::Refused(_)
            )
        }
    }
}
