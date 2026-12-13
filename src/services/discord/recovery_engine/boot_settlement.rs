use super::*;

#[path = "boot_settlement/pg_replay.rs"]
mod pg_replay;

pub async fn restore_inflight_turns(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) {
    let states = inflight::load_inflight_states(provider);
    let (states, mut boot) = super::receipt_settle::settle_boot(shared, states).await;
    observe_restore_inflight_snapshot(
        provider,
        &states,
        shared.restart.recovery_started_at.elapsed(),
    );
    if !states.is_empty() {
        Box::pin(super::restore_inflight::restore_inflight_states(
            http, shared, provider, states, &mut boot,
        ))
        .await;
        boot.settle_cleared(shared, provider).await;
    }
    pg_replay::spawn_pg_only(shared.pg_pool.as_ref(), provider.as_str());
}

fn observe_restore_inflight_snapshot(
    provider: &ProviderKind,
    states: &[inflight::InflightTurnState],
    boot_elapsed: std::time::Duration,
) {
    let current_generation = super::runtime_store::process_generation();
    tracing::info!(provider = %provider.as_str(), snapshot_rows = states.len(), boot_elapsed_ms = boot_elapsed.as_millis(), "restore_inflight snapshot loaded");
    for state in states
        .iter()
        .filter(|state| state.born_generation != 0 && state.born_generation == current_generation)
    {
        tracing::warn!(provider = %provider.as_str(), channel_id = state.channel_id, user_msg_id = state.user_msg_id, born_generation = state.born_generation, current_generation, boot_elapsed_ms = boot_elapsed.as_millis(), "restore_inflight snapshot contains a row authored by the running process");
    }
}
