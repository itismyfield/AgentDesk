use std::io;

use sqlx::PgPool;

use crate::domain::provider::ProviderKind;
use crate::services::cluster::intake_router_hook::{SessionOwnerResolution, resolve_session_owner};
use crate::services::cluster::node_registry::{
    list_worker_nodes, resolve_self_instance_id_without_config,
};
use crate::services::discord::host_defer_gate::host_decision_of;
use crate::services::discord::shared_data::SharedData;

const CLEAR_INSTRUCTION: &str = "세션을 초기화하세요";
const CLEAR_SESSIONS_READ_LIMIT: std::time::Duration = std::time::Duration::from_secs(1);

pub(super) async fn remote_clear_owner(
    shared: &SharedData,
    pool: &PgPool,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
) -> io::Result<Option<String>> {
    let local = resolve_self_instance_id_without_config();
    let active = ledger_owner(pool, provider, channel, &local, CLEAR_INSTRUCTION).await?;
    if active.as_ref().is_some_and(|node| node != &local) {
        return Ok(active);
    }
    let active_local = active.is_some();
    let sessions = remote_session(shared, pool, provider, channel, &local, active_local);
    match tokio::time::timeout(CLEAR_SESSIONS_READ_LIMIT, sessions).await {
        Ok(checked) => checked,
        Err(error) if active_local => Err(unread_owner(error)),
        Err(_) => {
            tracing::warn!(
                channel_id = channel.get(),
                "clear proceeds past a blocked sessions owner read"
            );
            Ok(None)
        }
    }
}

async fn remote_session(
    shared: &SharedData,
    pool: &PgPool,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
    local: &str,
    active_local: bool,
) -> io::Result<Option<String>> {
    use crate::services::session_host::host_decision::HostDecision;
    let hosted_local =
        crate::config::session_hosts::local_node().unwrap_or_else(|| local.to_owned());
    let mut execution_nodes = Vec::new();
    if (!active_local || hosted_local != local)
        && let HostDecision::Hosted { execution_node, .. } =
            host_decision_of(shared, provider, channel.get()).await
    {
        execution_nodes.push(execution_node);
    }
    match recorded_execution_nodes(pool, &shared.token_hash, provider, channel).await {
        Some(nodes) => execution_nodes.extend(nodes),
        None if active_local => return Err(unread_owner("hosted execution unavailable")),
        None => {}
    }
    execution_nodes.retain(|node| *node != hosted_local);
    if !execution_nodes.is_empty() {
        let online = online_nodes(pool).await?;
        execution_nodes.retain(|node| online.contains(node));
    }
    execution_nodes.sort_unstable();
    execution_nodes.dedup();
    if !active_local && execution_nodes.len() == 1 {
        return Ok(execution_nodes.pop());
    }
    reject_foreign_owner(&hosted_local, &execution_nodes, CLEAR_INSTRUCTION)?;
    let owner = session_owner(pool, provider, channel, local).await?;
    let foreign = live_foreign_owner(owner, "세션 초기화를")?;
    if active_local {
        reject_foreign_owner(local, foreign.as_slice(), CLEAR_INSTRUCTION)?;
    }
    Ok(foreign)
}

async fn recorded_execution_nodes(
    pool: &PgPool,
    discord_token_hash: &str,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
) -> Option<Vec<String>> {
    use crate::db::dispatched_session_canonical_identity::{
        CanonicalSessionIdentity, SessionIdentityKind,
    };
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, HostedRecord, HostedState, load_hosted_execution_pg,
    };
    let channel_id = channel.get().to_string();
    let key = HostedLookupKey::Canonical {
        provider: provider.as_str(),
        identity: CanonicalSessionIdentity {
            kind: SessionIdentityKind::DiscordChannel,
            discord_token_hash,
            channel_id: &channel_id,
        },
    };
    match load_hosted_execution_pg(pool, key).await {
        HostedLookup::Missing => Some(Vec::new()),
        HostedLookup::Found(row) => match row.record {
            HostedRecord::Known(execution) if execution.state != HostedState::Retired => Some(
                std::iter::once(execution.owner.owner_node)
                    .chain(execution.location.map(|location| location.execution_node))
                    .collect(),
            ),
            HostedRecord::Known(_) | HostedRecord::Legacy => Some(Vec::new()),
            HostedRecord::Unknown(_) => None,
        },
        _ => None,
    }
}

pub(super) async fn check_settings_row_owner(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
    local: &str,
    configured_node: Option<String>,
) -> io::Result<()> {
    const INSTRUCTION: &str = "설정을 변경하세요";
    let configured = reject_foreign_owner(local, configured_node.as_slice(), INSTRUCTION);
    let Some(pool) = shared.pg_pool.as_ref() else {
        return configured;
    };
    let (nodes, owner) = tokio::join!(
        recorded_execution_nodes(pool, &shared.token_hash, provider, channel),
        session_owner(pool, provider, channel, local),
    );
    let active = ledger_owner(pool, provider, channel, local, INSTRUCTION).await?;
    reject_foreign_owner(local, active.as_slice(), INSTRUCTION)?;
    if active.as_deref() == Some(local) {
        let nodes = nodes.ok_or_else(|| unread_owner("hosted execution unavailable"))?;
        reject_foreign_owner(local, &nodes, INSTRUCTION)?;
    } else {
        configured?;
    }
    let owner = owner?;
    if let SessionOwnerResolution::StaleOwners { instance_ids } = &owner {
        return Err(io::Error::other(format!(
            "정리되지 않은 소유 기록(노드 `{}`)이 남아 있어 설정 변경을 거절합니다.",
            instance_ids.join("`, `")
        )));
    }
    let foreign = live_foreign_owner(owner, "설정 변경을")?;
    reject_foreign_owner(local, foreign.as_slice(), INSTRUCTION)
}

async fn online_nodes(pool: &PgPool) -> io::Result<Vec<String>> {
    let nodes = list_worker_nodes(pool, worker_lease_ttl())
        .await
        .map_err(unread_owner)?;
    Ok(nodes
        .iter()
        .filter(|node| {
            node["status"]
                .as_str()
                .is_some_and(|status| status.eq_ignore_ascii_case("online"))
        })
        .filter_map(|node| node["instance_id"].as_str().map(str::to_owned))
        .collect())
}

fn worker_lease_ttl() -> u64 {
    crate::config::runtime_config()
        .cluster
        .lease_ttl_secs
        .max(1)
}

async fn session_owner(
    pool: &PgPool,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
    local: &str,
) -> io::Result<SessionOwnerResolution> {
    resolve_session_owner(
        pool,
        provider.as_str(),
        &channel.get().to_string(),
        local,
        worker_lease_ttl(),
        false,
    )
    .await
    .map_err(unread_owner)
}

fn live_foreign_owner(owner: SessionOwnerResolution, action: &str) -> io::Result<Option<String>> {
    match owner {
        SessionOwnerResolution::LiveForeign { instance_id, .. }
        | SessionOwnerResolution::LiveForeignIncompatible { instance_id, .. } => {
            Ok(Some(instance_id))
        }
        SessionOwnerResolution::ConflictingLiveOwners { instance_ids } => {
            Err(io::Error::other(format!(
                "여러 노드(`{}`)의 활성 소유 기록이 충돌하여 {action} 거절합니다.",
                instance_ids.join("`, `")
            )))
        }
        SessionOwnerResolution::NoOwner
        | SessionOwnerResolution::LiveLocal { .. }
        | SessionOwnerResolution::StaleOwners { .. } => Ok(None),
    }
}

async fn ledger_owner(
    pool: &PgPool,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
    local: &str,
    instruction: &str,
) -> io::Result<Option<String>> {
    let rows: Vec<(String, bool)> = sqlx::query_as(
        "SELECT owner_instance_id, generation = (
             SELECT MAX(generation) FROM intake_session_owners
             WHERE raw_channel_id = $1 AND provider = $2
         ) FROM intake_session_owners
         WHERE raw_channel_id = $1 AND provider = $2 AND status = 'active'",
    )
    .bind(channel.get().to_string())
    .bind(provider.as_str())
    .fetch_all(pool)
    .await
    .map_err(unread_owner)?;
    if let [(owner, true)] = rows.as_slice() {
        return Ok(Some(owner.clone()));
    }
    let owners: Vec<_> = rows.into_iter().map(|(owner, _)| owner).collect();
    reject_foreign_owner(local, &owners, instruction)?;
    Ok(None)
}

fn unread_owner(error: impl std::fmt::Display) -> io::Error {
    tracing::warn!(%error, "session owner lookup failed");
    io::Error::other("세션 소유 노드를 확인하지 못했어요.")
}

fn reject_foreign_owner(local: &str, owners: &[String], instruction: &str) -> io::Result<()> {
    if let Some(owner) = owners.iter().find(|owner| owner.trim() != local) {
        return Err(io::Error::other(format!(
            "노드 `{owner}` 소유 채널입니다. 소유 노드에서 {instruction}."
        )));
    }
    Ok(())
}
