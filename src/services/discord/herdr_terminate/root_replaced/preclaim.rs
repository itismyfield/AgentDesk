//! Prepares only a locally owned Bound execution already known to need root recovery.

use super::{Recovery, RootReplacedCandidate, candidate_for, current, local, remember_candidate};
use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
use crate::services::discord::recovery_engine::{herdr_reader, herdr_server_replaced as replaced};
use crate::services::discord::{ChannelId, SharedData};
use crate::services::provider::ProviderKind;
use crate::services::session_host::{GrantedServer, herdr_endpoints};
use std::sync::Arc;

pub struct Held;

pub(in crate::services::discord) async fn hold_queued_input(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Result<bool, Held> {
    if before_idle(shared, provider, channel).await?
        || replaced::holds_input(shared, provider, channel)
            .await
            .is_none()
    {
        return Ok(false);
    }
    replaced::request(shared, provider, channel);
    Ok(true)
}

/// Returns true only for a fresh exact match; legacy dequeue may omit its broad server hold.
pub async fn before_idle(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Result<bool, Held> {
    if !matches!(provider, ProviderKind::Claude | ProviderKind::Codex) {
        return Ok(false);
    }
    // A thread's Bound execution runs on its parent's endpoint.
    use crate::services::session_host::thread_host::{PolicyHost, parent_policy};
    let PolicyHost::Hosted { endpoint, .. } = parent_policy(channel.get()) else {
        return Ok(false);
    };
    if crate::config::session_hosts::local_node().as_deref()
        != Some(endpoint.execution_node.as_str())
    {
        return Ok(false);
    }
    let Some(pool) = shared.pg_pool.as_ref() else {
        return Ok(false);
    };
    let Some(row) = replaced::canonical_row(pool, &shared.token_hash, provider, channel).await
    else {
        return Ok(false);
    };
    let HostedRecord::Known(record) = &row.record else {
        return Ok(false);
    };
    if record.state != HostedState::Bound
        || local(shared, record).ok().as_ref() != Some(&(provider.clone(), channel))
        || current(pool, &row).await.is_err()
    {
        return Ok(false);
    }
    let previous = candidate_for(&row);
    let server_replaced = if previous.is_none() {
        let held = replaced::local_endpoint(shared, channel.get())
            .and_then(|launch| replaced::on_endpoint(&row, &launch).map(|nonce| (launch, nonce)));
        match held {
            Some((launch, nonce)) => matches!(
                replaced::granted_server(&launch, &nonce).await,
                Some(GrantedServer::Replaced(_))
            ),
            None => false,
        }
    } else {
        false
    };
    if previous.is_none() && !server_replaced {
        return Ok(false);
    }
    let observed = match herdr_reader::prepare_root_replaced_candidate(&row) {
        Ok(probe) => tokio::task::spawn_blocking(move || probe.observe())
            .await
            .ok(),
        Err(_) => None,
    };
    let candidate = match observed {
        Some(Ok(None)) => {
            if let (Some(host), Some(at)) = (herdr_endpoints().launch_host(), &record.location) {
                let launch = crate::services::herdr_launch::HerdrLaunchEndpoint {
                    execution_node: at.execution_node.clone(),
                    config_key: at.endpoint_config_key.clone(),
                    socket_addr: at.socket_addr.clone(),
                    herdr_session: at.named_session.clone(),
                };
                host.prepare_existing_policy(&launch, &record.execution_nonce)
                    .await
                    .map_err(|_| Held)?;
            }
            return Ok(true);
        }
        Some(Ok(Some(candidate))) => candidate,
        // A replaced server supplies only the candidate; strict recovery still proves its end.
        _ => previous.unwrap_or_else(|| RootReplacedCandidate(row.clone())),
    };
    remember_candidate(&candidate);
    match super::recover(shared, pool, &candidate, None).await {
        Recovery::Retired => Ok(false),
        Recovery::Held(_) | Recovery::RetiredCleanupPending(_) => Err(Held),
    }
}
