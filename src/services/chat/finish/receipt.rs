#[cfg(unix)]
use super::finish::execution_context::ExecutionContext;
use crate::services::tui_input::input_key::is_discord_key;

#[cfg(unix)]
pub(in crate::services::chat) async fn commit_native_receipt(
    pool: &sqlx::PgPool,
    turn: &ExecutionContext,
    origins: &[String],
    confirmed_at: chrono::DateTime<chrono::Utc>,
    outcome: crate::db::turns::TerminalOutcome,
    usage: Option<crate::db::turns::TurnTokenUsage>,
) -> Result<(), String> {
    use crate::db::turns::{
        TurnReceipt, discord_turn_id, record_native_turn_receipt, recorded_origins,
    };
    if turn.user_msg_id == 0
        || turn.channel_id == 0
        || turn.turn_nonce.as_deref().is_none_or(str::is_empty)
    {
        return Err("native receipt episode mismatch".into());
    }
    let turn_id = discord_turn_id(turn.channel_id, turn.user_msg_id);
    let channel = turn.logical_channel_id.unwrap_or(turn.channel_id);
    let receipt = TurnReceipt {
        turn_id: &turn_id,
        channel_id: &channel.to_string(),
        agent_id: None,
        provider: turn.provider.as_str(),
        session_key: turn.session_key.as_deref(),
        started_at: Some(turn.started_at.as_str()),
        consumed_origin_ids: &recorded_origins(&turn_id, origins, turn.person_wrote),
        outcome,
        confirmed_at,
    };
    record_native_turn_receipt(pool, &receipt, usage, turn.thread_id)
        .await
        .map_err(|error| error.to_string())
}

pub(in crate::services::chat) fn delivery_origins(
    channel_id: u64,
    input: &crate::services::turn_orchestrator::native_settlement::Attribution,
) -> impl Iterator<Item = String> {
    input
        .originals()
        .filter(|&id| is_discord_key(id))
        .map(move |id| crate::db::turns::discord_delivery_origin(channel_id, id))
}

pub use crate::services::queue::settle_v2_drops;

#[cfg(all(test, unix))]
#[path = "receipt_tests.rs"]
mod tests;

#[cfg(all(test, unix))]
#[path = "receipt/relay_state_contract_refs"]
mod relay_state_contract_refs {
    #[test]
    fn contract_symbols_exist() {
        let _ = super::commit_native_receipt;
        let _ = super::delivery_origins;
    }
}
