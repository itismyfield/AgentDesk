use super::{AttemptId, SharedData, Ticket};
use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, HostedObservation};
use crate::services::claude::herdr_turn::{HoldRelease, release_hold};
use crate::services::discord::herdr_terminate::{read_end, retire_confirmed};
use crate::services::discord::native_owners::ChannelOwner;
use crate::services::discord::queue_io::retained_notice;
use crate::services::discord::session_transition::SessionTransitionLease;
use crate::services::session_host::herdr_endpoints;
use crate::services::tui_o::writer::host::{no_debt, process_readiness};
use poise::serenity_prelude::ChannelId;

pub(super) async fn end_exited(
    shared: &SharedData,
    pool: &sqlx::PgPool,
    channel: ChannelId,
    owner: &ChannelOwner,
    row: &HostedObservation,
    record: &HostedExecution,
    active: Vec<(AttemptId, Ticket)>,
) -> Result<bool, String> {
    let provider = shared.provider.as_str();
    let nonce = record.execution_nonce.as_str();
    let Ok(_transition) = SessionTransitionLease::try_acquire(shared, channel) else {
        return Ok(false);
    };
    let Some(target) = herdr_endpoints().target(record) else {
        return Ok(false);
    };
    let Ok(herdr_event) = read_end(target, record.clone()).await else {
        return Ok(false);
    };
    let mailbox = shared.mailbox(channel);
    let current = mailbox
        .try_snapshot()
        .await
        .map_err(|_| "native mailbox unavailable")?;
    let Some((id, ticket)) = active.into_iter().find(|(_, ticket)| {
        ticket.key.execution_nonce() == Some(nonce)
            && ticket.owning_episode.as_ref().is_some_and(|episode| {
                current.active_turn_nonce.as_deref() == Some(episode.turn_nonce.as_str())
                    && current.active_user_message_id.map(|id| id.get())
                        == Some(episode.user_message_id)
            })
    }) else {
        return Ok(false);
    };
    if process_readiness().undelivered(channel.get()).is_some() {
        no_debt(channel.get(), ticket.source.as_ref()).await?;
    }
    let state = owner.lock().await;
    let settlement = state.settlement();
    if settlement
        .clear_fence()
        .is_some_and(|clear| !clear.confirmed())
        || !settlement
            .attempt(&id)
            .is_some_and(|attempt| attempt.phase.unresolved())
        || state.native_ticket(&id).as_ref() != Some(&ticket)
    {
        return Ok(false);
    }
    retained_notice::provider_exit(pool, provider, channel.get(), nonce).await?;
    retire_confirmed(pool, row, record)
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
        herdr_event,
        "provider execution ended during its turn"
    );
    match release_hold(nonce) {
        HoldRelease::Released => Ok(true),
        kept => Err(format!("ended execution input hold: {kept:?}")),
    }
}
