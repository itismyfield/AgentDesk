use super::mailbox::{MailboxExecution, peeked_provider_mailbox_state};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedRecord, HostedState, load_mailbox_executions_pg,
};
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::session_host::{HostLiveness, registry::recorded_liveness_reader};
use crate::services::turn_orchestrator::ChannelMailboxSnapshot;
use futures::{StreamExt, stream};
use sqlx::PgPool;
use std::collections::HashMap;
use tokio::time::{Instant, timeout_at};

async fn observations(
    pool: &PgPool,
    provider: &ProviderKind,
    token_hash: &str,
    channels: &[u64],
    deadline: Instant,
) -> HashMap<u64, (HostedLookup, String)> {
    if channels.is_empty() || Instant::now() >= deadline {
        return HashMap::new();
    }
    timeout_at(
        deadline,
        load_mailbox_executions_pg(pool, provider.as_str(), token_hash, channels),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or_default()
}

async fn observe(
    snapshot: &ChannelMailboxSnapshot,
    row: Option<(HostedLookup, String)>,
    deadline: Instant,
) -> MailboxExecution {
    use MailboxExecution::*;
    let Some((HostedLookup::Found(found), revision)) = row else {
        return Unconfirmed;
    };
    let HostedRecord::Known(record) = found.record else {
        return Unconfirmed;
    };
    let owner = &record.owner;
    if record.external().is_some()
        || record.state == HostedState::Pending
        || crate::config::session_hosts::local_node().as_deref() != Some(owner.owner_node.as_str())
        || Instant::now() >= deadline
    {
        return Unconfirmed;
    }
    if !(record.state == HostedState::Retired && record.on_retired_host()) {
        let Some(read) = recorded_liveness_reader(&record) else {
            return Unconfirmed;
        };
        match timeout_at(deadline, tokio::task::spawn_blocking(read)).await {
            Ok(Ok(HostLiveness::Live)) => return Alive,
            Ok(Ok(HostLiveness::DeadOrAbsent)) => {}
            _ => return Unconfirmed,
        }
    }
    let token_generation = if let Some(token) = &snapshot.cancel_token {
        let Some(state) = token.hosted_interrupt_state() else {
            return Unconfirmed;
        };
        if state.owner != record.owner
            || token.turn_nonce().is_none()
            || token.tmux_session_name().as_deref() != Some(record.owner.logical_key.as_str())
            || !state.submission.try_lock().is_ok_and(|input| {
                state.execution_nonce(&input) == Some(record.execution_nonce.as_str())
            })
        {
            return Unconfirmed;
        }
        let boot = adk_runtime::services::process_boot::initialize();
        Some(format!(
            "{}/{}",
            boot.id,
            token.claude_interrupt_generation()
        ))
    } else {
        None
    };
    Ended {
        nonce: record.execution_nonce,
        revision,
        token_generation,
    }
}

pub(super) async fn observe_all(
    pool: Option<&PgPool>,
    provider: Option<&ProviderKind>,
    token_hash: &str,
    mailboxes: &[(&ChannelId, &ChannelMailboxSnapshot)],
    deadline: Instant,
) -> HashMap<ChannelId, MailboxExecution> {
    let (Some(pool), Some(provider)) = (pool, provider) else {
        return HashMap::new();
    };
    let ids: Vec<_> = mailboxes.iter().map(|(channel, _)| channel.get()).collect();
    let mut rows = observations(pool, provider, token_hash, &ids, deadline).await;
    let mut work = Vec::with_capacity(mailboxes.len());
    for &(channel, snapshot) in mailboxes {
        let row = rows.remove(&channel.get());
        work.push(async move { (*channel, observe(snapshot, row, deadline).await) });
    }
    stream::iter(work).buffer_unordered(12).collect().await
}

#[derive(Debug)]
pub enum MailboxRepairError {
    BeforeRelease(sqlx::Error),
    AfterRelease(sqlx::Error),
}

pub async fn repair_ended_mailbox(
    registry: &super::HealthRegistry,
    provider: &ProviderKind,
    channel: ChannelId,
    expected: &MailboxExecution,
    message: Option<u64>,
    has_token: bool,
) -> Result<Option<u64>, MailboxRepairError> {
    use crate::db::dispatched_sessions::termination::prepare_mailbox_disconnect_pg;
    use crate::services::chat::relay_health::RelayActiveTurn;
    use MailboxRepairError::{AfterRelease, BeforeRelease};
    use std::time::Duration;

    let MailboxExecution::Ended { revision, .. } = expected else {
        return Ok(None);
    };
    let Some(shared) = registry
        .shared_for_provider_on_channel(provider, channel)
        .await
    else {
        return Ok(None);
    };
    let lock = shared.session_transition_locks.lock(channel);
    let Ok(_guard) = lock.try_lock() else {
        return Ok(None);
    };
    let Some(pool) = shared.pg_pool.as_ref() else {
        return Ok(None);
    };
    let Some(handle) = shared.mailbox_peek(channel) else {
        return Ok(None);
    };
    let Ok(before) = handle.try_snapshot().await else {
        return Ok(None);
    };
    if before.cancel_token.is_some() != has_token
        || before.active_user_message_id.map(|id| id.get()) != message
        || message.is_some() != has_token
    {
        return Ok(None);
    }
    let original_name = before
        .cancel_token
        .as_ref()
        .and_then(|token| token.tmux_session_name());
    let deadline = Instant::now() + Duration::from_millis(1500);
    let row = observations(
        pool,
        provider,
        &shared.token_hash,
        &[channel.get()],
        deadline,
    )
    .await
    .remove(&channel.get());
    if observe(&before, row, deadline).await != *expected {
        return Ok(None);
    }
    let session =
        super::session_enrichment::SessionEnrichment::load(&shared, Some(provider), channel).await;
    let (relay, _) = super::relay_snapshot::build_relay_health_snapshot(
        provider.as_str(),
        channel.get(),
        &before,
        &session,
        session.tmux_session.clone(),
    );
    if relay.active_turn == RelayActiveTurn::ExplicitBackground
        || relay.delivery_active
        || relay.tmux_alive == Some(true)
        || shared.restart.recovering_channels.contains_key(&channel)
    {
        return Ok(None);
    }
    let Some(_admission) = shared.mailboxes.try_exclude_admission(channel) else {
        return Ok(None);
    };
    let pending = peeked_provider_mailbox_state(&shared, provider, channel.get()).await;
    if pending.holds_input || pending.recovery_started {
        return Ok(None);
    }
    let mut tx = pool.begin().await.map_err(BeforeRelease)?;
    let Some(changed) =
        prepare_mailbox_disconnect_pg(&mut tx, &channel.to_string(), revision, has_token)
            .await
            .map_err(BeforeRelease)?
    else {
        return Ok(None);
    };
    if !shared
        .mailbox_peek(channel)
        .is_some_and(|current| current.same_actor(&handle))
    {
        return Ok(None);
    }
    if let (Some(actor), Some(id)) = (before.cancel_token, before.active_user_message_id) {
        let Some(name) = original_name else {
            return Ok(None);
        };
        let result = handle
            .finish_ended_mailbox(actor, id, name, shared.queue_persistence_context(provider))
            .await;
        if result.removed_token.is_none() {
            return Ok(None);
        }
        crate::services::chat::saturating_decrement_global_active(&shared);
    } else {
        let Ok(now) = handle.try_snapshot().await else {
            return Ok(None);
        };
        if now.cancel_token.is_some()
            || now.active_user_message_id.is_some()
            || now.holds_input()
            || now.recovery_started_at.is_some()
            || now.active_turn_kind.is_background()
        {
            return Ok(None);
        }
    }
    tx.commit().await.map_err(|error| {
        if has_token {
            AfterRelease(error)
        } else {
            BeforeRelease(error)
        }
    })?;
    Ok(Some(changed))
}
