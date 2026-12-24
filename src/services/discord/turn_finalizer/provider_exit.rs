use super::{Arc, ChannelId, ChannelOwner, SharedData, canonical_host};
use crate::db::dispatched_sessions::hosted_execution::{HostedLookup, HostedRecord, HostedState};
use crate::services::claude::herdr_turn::{HoldRelease, release_hold};
use crate::services::discord::herdr_terminate::{read_end, retire_confirmed};
use crate::services::discord::queue_io::retained_notice;
use crate::services::discord::session_transition::SessionTransitionLease;
use crate::services::session_host::herdr_endpoints;
use crate::services::tui_o::writer::host::{drained, process_readiness};

async fn holds_open_turn(owner: &ChannelOwner, provider: &str, nonce: &str) -> bool {
    let state = owner.lock().await;
    let settlement = state.settlement();
    settlement
        .clear_fence()
        .is_none_or(|clear| clear.confirmed())
        && settlement
            .held_recovery_candidates(provider)
            .iter()
            .any(|(_, group, keyed)| *keyed && group.0.attempt.target.execution_nonce == nonce)
}

pub(super) async fn end_exited(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    owner: &ChannelOwner,
) -> Result<(), String> {
    let provider = shared.provider.as_str();
    if owner
        .lock()
        .await
        .settlement()
        .held_recovery_candidates(provider)
        .is_empty()
    {
        return Ok(());
    }
    let pool = shared
        .pg_pool
        .as_ref()
        .ok_or("provider exit database unavailable")?;
    let Ok(_transition) = SessionTransitionLease::try_acquire(shared.as_ref(), channel) else {
        return Ok(());
    };
    let HostedLookup::Found(row) = canonical_host(shared, pool, channel).await else {
        return Ok(());
    };
    let HostedRecord::Known(record) = &row.record else {
        return Ok(());
    };
    let nonce = record.execution_nonce.as_str();
    if record.state != HostedState::Bound
        || record.external().is_some()
        || !holds_open_turn(owner, provider, nonce).await
    {
        return Ok(());
    }
    let Some(target) = herdr_endpoints().target(record) else {
        return Ok(());
    };
    let Ok(herdr_event) = read_end(target, (**record).clone()).await else {
        return Ok(());
    };
    if process_readiness().undelivered(channel.get()).is_some() {
        drained(channel.get(), std::time::Duration::ZERO).await?;
    }
    if !holds_open_turn(owner, provider, nonce).await {
        return Ok(());
    }
    retained_notice::provider_exit(pool, provider, channel.get(), nonce).await?;
    retire_confirmed(pool, &row, record)
        .await
        .map_err(|error| format!("{error:?}"))?;
    let process = record
        .expected
        .as_ref()
        .map(|expected| &expected.provider_process);
    tracing::info!(
        event = "herdr_provider_exit",
        channel_id = channel.get(),
        provider,
        execution_nonce = nonce,
        provider_pid = process.map(|process| process.pid),
        provider_start = process.map(|process| process.start.as_str()),
        exit_code = "unknown",
        signal = "unknown",
        herdr_event,
        "provider execution ended during its turn"
    );
    match release_hold(nonce) {
        HoldRelease::Released => Ok(()),
        kept => Err(format!("ended execution input hold: {kept:?}")),
    }
}
