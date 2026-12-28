use super::super::gateway_lease_recovery::gateway_lease_application_name;
use super::expiry::gateway_lease_idle_expiry;
use crate::domain::provider::ProviderKind;
use crate::services::cluster::readiness::{gateway_capable_peer, gateway_execution_reasons};
use crate::services::discord::runtime_bootstrap::GatewayHandbackBreaker;
use crate::services::discord::{
    gateway_holder::discord_gateway_lock_id,
    shared_state::gateway_lease_diagnostics::{Diagnostics, LeaseResult},
};
use std::time::Duration;

pub(in crate::services::discord::runtime_bootstrap) async fn try_acquire_standby_gateway(
    pool: &sqlx::PgPool,
    token_hash: &str,
    provider: &ProviderKind,
    handback_breaker: &mut GatewayHandbackBreaker,
    diagnostics: &Diagnostics,
) -> Result<Option<crate::db::postgres::AdvisoryLockLease>, String> {
    if !gateway_execution_available(pool, token_hash, provider).await {
        return Ok(None);
    }
    diagnostics.context(
        pool,
        "standby",
        provider.as_str(),
        discord_gateway_lock_id(token_hash),
    );
    try_acquire_observing_handback(pool, token_hash, provider, handback_breaker, diagnostics).await
}

pub(super) async fn gateway_execution_available(
    pool: &sqlx::PgPool,
    token_hash: &str,
    provider: &ProviderKind,
) -> bool {
    let Some(config) = crate::config::snapshot().filter(|config| config.cluster.enabled) else {
        return true;
    };
    let reasons = gateway_execution_reasons(provider).await;
    if reasons.is_empty() {
        return true;
    }
    let self_id = resolve_self_instance_id_for_preference(&config.cluster).await;
    let nodes = match crate::services::cluster::node_registry::list_worker_nodes(
        pool,
        config.cluster.lease_ttl_secs.max(1),
    )
    .await
    {
        Ok(nodes) => nodes,
        Err(error) => {
            tracing::warn!(%error, "GATEWAY-LEASE: could not read worker_nodes; deferring lease");
            return false;
        }
    };
    let peer = gateway_capable_peer(&nodes, &self_id, provider, token_hash);
    tracing::info!(
        provider = provider.as_str(),
        ?reasons,
        ?peer,
        "GATEWAY-LEASE: local execution unavailable; {}",
        if peer.is_some() {
            "standing by for a capable peer"
        } else {
            "no capable peer, acquiring anyway"
        }
    );
    peer.is_none()
}

pub(super) async fn resolve_self_instance_id_for_preference(
    cluster: &crate::config::ClusterConfig,
) -> String {
    if let Some(configured) = cluster
        .instance_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return configured.to_string();
    }
    crate::services::cluster::node_registry::wait_for_self_instance_id(Duration::from_secs(10))
        .await
}

pub(super) async fn refresh_gateway_waiter(pool: &sqlx::PgPool) -> Result<(), String> {
    use crate::services::cluster::node_registry;

    node_registry::refresh_worker_node_runtime_capabilities(
        pool,
        &node_registry::resolve_self_instance_id_without_config(),
    )
    .await
}

pub(in crate::services::discord::runtime_bootstrap) async fn try_acquire_observing_handback(
    pool: &sqlx::PgPool,
    token_hash: &str,
    provider: &ProviderKind,
    handback_breaker: &mut GatewayHandbackBreaker,
    diagnostics: &Diagnostics,
) -> Result<Option<crate::db::postgres::AdvisoryLockLease>, String> {
    let mut tried = false;
    let acquired = crate::db::postgres::AdvisoryLockLease::try_acquire_named_expiring_observed(
        pool,
        discord_gateway_lock_id(token_hash),
        format!("discord gateway {}", provider.as_str()),
        gateway_lease_application_name(provider),
        gateway_lease_idle_expiry(&crate::config::snapshot().unwrap_or_default().cluster),
        |event| {
            tried = true;
            diagnostics.attempt(event);
        },
    )
    .await;
    if acquired.is_err() && !tried {
        diagnostics.record(LeaseResult::Err);
    }
    handback_breaker.observe(acquired.as_ref().map(Option::is_some).map_err(|_| ()));
    let failure = match &acquired {
        Ok(Some(_)) => None,
        Ok(None) => Some(LeaseResult::Held),
        Err(_) => Some(LeaseResult::Err),
    };
    if let Some(result) = failure {
        diagnostics
            .failure(pool, discord_gateway_lock_id(token_hash), result, false)
            .await;
    }
    acquired
}
