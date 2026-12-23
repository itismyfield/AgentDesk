#[cfg(unix)]
use super::turn_finalizer::execution_context::ExecutionContext;
use crate::services::provider::ProviderKind;
use crate::services::tui_input::input_key::is_discord_key;

#[cfg(unix)]
pub(in crate::services::discord) async fn commit_native_receipt(
    pool: &sqlx::PgPool,
    turn: &ExecutionContext,
    origins: &[String],
    confirmed_at: chrono::DateTime<chrono::Utc>,
    outcome: crate::db::turns::TerminalOutcome,
) -> Result<(), String> {
    use crate::db::turns::{TurnReceipt, discord_turn_id, record_native_turn_receipt};
    if turn.user_msg_id == 0
        || turn.channel_id == 0
        || turn.turn_nonce.as_deref().is_none_or(str::is_empty)
    {
        return Err("native receipt episode mismatch".into());
    }
    let channel = turn.logical_channel_id.unwrap_or(turn.channel_id);
    let receipt = TurnReceipt {
        turn_id: &discord_turn_id(turn.channel_id, turn.user_msg_id),
        channel_id: &channel.to_string(),
        agent_id: None,
        provider: turn.provider.as_str(),
        session_key: turn.session_key.as_deref(),
        started_at: Some(turn.started_at.as_str()),
        consumed_origin_ids: origins,
        outcome,
        confirmed_at,
    };
    record_native_turn_receipt(pool, &receipt)
        .await
        .map_err(|error| error.to_string())
}

pub(in crate::services::discord) async fn legacy_receipt_allowed(
    provider: &ProviderKind,
    token: &str,
    channel: u64,
    message: u64,
) -> bool {
    #[cfg(unix)]
    if provider.is_supported() {
        let provider = provider.as_str().to_owned();
        let Some(runtime) = super::runtime_store::runtime_root() else {
            return false;
        };
        let token = token.to_owned();
        return matches!(
            tokio::task::spawn_blocking(move || {
                crate::services::turn_orchestrator::native_settlement::boot::claims_input(
                    &runtime,
                    &provider,
                    &token,
                    channel,
                    |attr| {
                        attr.owning_episode
                            .as_ref()
                            .is_some_and(|episode| episode.user_message_id == message)
                    },
                )
            })
            .await,
            Ok(Ok(false))
        );
    }
    #[cfg(not(unix))]
    let _ = (provider, token, channel, message);
    true
}

pub(in crate::services::discord) fn delivery_origins(
    channel_id: u64,
    primary: u64,
    sources: &[u64],
) -> impl Iterator<Item = String> {
    std::iter::once(primary)
        .chain(sources.iter().copied().filter(move |&id| id != primary))
        .filter(|&id| is_discord_key(id))
        .map(move |id| crate::db::turns::discord_delivery_origin(channel_id, id))
}

/// Removed inputs' owed receipts settle in the queue layer that also settles a forced purge.
pub use crate::services::queue::settle_v2_drops;

#[cfg(all(test, unix))]
#[path = "receipt_settle_tests.rs"]
mod tests;

#[cfg(all(test, unix))]
mod relay_state_contract_refs {
    #[test]
    fn contract_symbols_exist() {
        let _ = super::commit_native_receipt;
        let _ = super::delivery_origins;
        let _ = crate::services::discord::outbound::completed_turn_ledger::o_pending::project;
    }
}
