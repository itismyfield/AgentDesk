use std::io;

use poise::serenity_prelude as serenity;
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

pub(super) async fn check_clear_owner(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: serenity::ChannelId,
) -> io::Result<()> {
    let Some(pool) = shared.pg_pool.as_ref() else {
        return Ok(());
    };
    let local = resolve_self_instance_id_without_config();
    reject_foreign_ledger_owner(pool, provider, channel, &local, CLEAR_INSTRUCTION).await?;
    let sessions = reject_foreign_session(shared, pool, provider, channel, &local);
    match tokio::time::timeout(CLEAR_SESSIONS_READ_LIMIT, sessions).await {
        Ok(checked) => checked,
        Err(_) => {
            tracing::warn!(
                channel_id = channel.get(),
                "clear proceeds past a blocked sessions owner read"
            );
            Ok(())
        }
    }
}

async fn reject_foreign_session(
    shared: &SharedData,
    pool: &PgPool,
    provider: &ProviderKind,
    channel: serenity::ChannelId,
    local: &str,
) -> io::Result<()> {
    use crate::db::dispatched_session_canonical_identity::{
        CanonicalSessionIdentity, SessionIdentityKind,
    };
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, HostedRecord, HostedState, load_hosted_execution_pg,
    };
    use crate::services::session_host::host_decision::HostDecision;
    let herdr_local =
        crate::config::session_hosts::local_node().unwrap_or_else(|| local.to_owned());
    let mut execution_nodes = Vec::new();
    if let HostDecision::Hosted { execution_node, .. } =
        host_decision_of(shared, provider, channel.get()).await
    {
        execution_nodes.push(execution_node);
    }
    let channel_id = channel.get().to_string();
    let key = HostedLookupKey::Canonical {
        provider: provider.as_str(),
        identity: CanonicalSessionIdentity {
            kind: SessionIdentityKind::DiscordChannel,
            discord_token_hash: &shared.token_hash,
            channel_id: &channel_id,
        },
    };
    if let HostedLookup::Found(row) = load_hosted_execution_pg(pool, key).await
        && let HostedRecord::Known(execution) = row.record
        && execution.state != HostedState::Retired
    {
        execution_nodes.push(execution.owner.owner_node);
        execution_nodes.extend(execution.location.map(|location| location.execution_node));
    }
    execution_nodes.retain(|node| *node != herdr_local);
    if !execution_nodes.is_empty() {
        let online = online_nodes(pool).await?;
        execution_nodes.retain(|node| online.contains(node));
    }
    reject_foreign_owner(&herdr_local, &execution_nodes, CLEAR_INSTRUCTION)?;
    let owner = session_owner(pool, provider, channel, local).await?;
    reject_live_foreign_owner(&owner, local, "세션 초기화를", CLEAR_INSTRUCTION)
}

pub(super) async fn check_settings_row_owner(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: serenity::ChannelId,
    local: &str,
) -> io::Result<()> {
    const INSTRUCTION: &str = "설정을 변경하세요";
    let Some(pool) = shared.pg_pool.as_ref() else {
        return Ok(());
    };
    let owner = session_owner(pool, provider, channel, local).await?;
    if let SessionOwnerResolution::StaleOwners { instance_ids } = &owner {
        return Err(io::Error::other(format!(
            "정리되지 않은 소유 기록(노드 `{}`)이 남아 있어 설정 변경을 거절합니다.",
            instance_ids.join("`, `")
        )));
    }
    reject_live_foreign_owner(&owner, local, "설정 변경을", INSTRUCTION)?;
    reject_foreign_ledger_owner(pool, provider, channel, local, INSTRUCTION).await
}

pub(in crate::services::discord) async fn online_nodes(pool: &PgPool) -> io::Result<Vec<String>> {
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
    channel: serenity::ChannelId,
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

fn reject_live_foreign_owner(
    owner: &SessionOwnerResolution,
    local: &str,
    action: &str,
    instruction: &str,
) -> io::Result<()> {
    match owner {
        SessionOwnerResolution::LiveForeign { instance_id, .. }
        | SessionOwnerResolution::LiveForeignIncompatible { instance_id, .. } => {
            reject_foreign_owner(local, std::slice::from_ref(instance_id), instruction)
        }
        SessionOwnerResolution::ConflictingLiveOwners { instance_ids } => {
            Err(io::Error::other(format!(
                "여러 노드(`{}`)의 활성 소유 기록이 충돌하여 {action} 거절합니다.",
                instance_ids.join("`, `")
            )))
        }
        SessionOwnerResolution::NoOwner
        | SessionOwnerResolution::LiveLocal { .. }
        | SessionOwnerResolution::StaleOwners { .. } => Ok(()),
    }
}

async fn reject_foreign_ledger_owner(
    pool: &PgPool,
    provider: &ProviderKind,
    channel: serenity::ChannelId,
    local: &str,
    instruction: &str,
) -> io::Result<()> {
    let owners: Vec<String> = sqlx::query_scalar(
        "SELECT owner_instance_id FROM intake_session_owners
         WHERE raw_channel_id = $1 AND provider = $2 AND status = 'active'",
    )
    .bind(channel.get().to_string())
    .bind(provider.as_str())
    .fetch_all(pool)
    .await
    .map_err(unread_owner)?;
    reject_foreign_owner(local, &owners, instruction)
}

fn unread_owner(error: impl std::fmt::Display) -> io::Error {
    tracing::warn!(%error, "session owner lookup failed");
    io::Error::other("세션 소유 노드를 확인하지 못했어요.")
}

pub(super) fn reject_foreign_owner(
    local: &str,
    owners: &[String],
    instruction: &str,
) -> io::Result<()> {
    if let Some(owner) = owners.iter().find(|owner| owner.trim() != local) {
        return Err(io::Error::other(format!(
            "노드 `{owner}` 소유 채널입니다. 소유 노드에서 {instruction}."
        )));
    }
    Ok(())
}
