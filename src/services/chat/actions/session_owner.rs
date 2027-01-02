use std::io;

use crate::db::dispatched_sessions::hosted_execution::HostedLookup;
use crate::services::session_host::surface_policy::effective_home;
use sqlx::{PgPool, Row, postgres::PgRow, types::Json};

use crate::domain::provider::ProviderKind;
use crate::services::chat::previous_provider_session::canonical_lookup;
use crate::services::chat::state::SharedData;
use crate::services::cluster::intake_router_hook::SessionOwnerResolution;
use crate::services::cluster::node_registry::{
    list_worker_nodes, resolve_self_instance_id_without_config,
};

const CLEAR_INSTRUCTION: &str = "대화 세션을 초기화해 주세요";
pub(super) const CLEAR_SESSIONS_READ_LIMIT: std::time::Duration = std::time::Duration::from_secs(1);

macro_rules! ledger_sql {
    () => {
        "
    SELECT COALESCE(jsonb_agg(jsonb_build_array(owner_instance_id, generation = latest))
                    FILTER (WHERE status = 'active'), '[]'::jsonb) AS owners
    FROM (
        SELECT owner_instance_id, generation, status, MAX(generation) OVER () AS latest
        FROM intake_session_owners WHERE raw_channel_id = $1 AND provider = $2
    ) history"
    };
}

pub async fn remote_clear_owner(
    shared: &SharedData,
    pool: &PgPool,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
) -> io::Result<Option<String>> {
    let local = resolve_self_instance_id_without_config();
    let read = clear_owner_row(pool, provider, channel, &shared.token_hash);
    let (active, snapshot) = match tokio::time::timeout(CLEAR_SESSIONS_READ_LIMIT, read).await {
        Ok(result) => {
            let row = result?;
            let owners = row.try_get("owners").map_err(unread_owner)?;
            (classify_ledger(owners, &local, CLEAR_INSTRUCTION)?, Ok(row))
        }
        Err(error) => (
            ledger_owner(pool, provider, channel, &local, CLEAR_INSTRUCTION).await?,
            Err(error),
        ),
    };
    if active.as_ref().is_some_and(|node| node != &local) {
        return Ok(active);
    }
    let active_local = active.is_some();
    match snapshot {
        Ok(snapshot) => {
            remote_session(shared, provider, channel, &local, active_local, snapshot).await
        }
        Err(error)
            if active_local || effective_home(channel.get()).is_some_and(|node| node != local) =>
        {
            Err(unread_owner(error))
        }
        Err(_) => {
            tracing::warn!(
                channel_id = channel.get(),
                "clear proceeds past a blocked sessions owner read"
            );
            Ok(None)
        }
    }
}

async fn clear_owner_row(
    pool: &PgPool,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
    token_hash: &str,
) -> io::Result<PgRow> {
    const QUERY: &str = concat!(
        "WITH ledger AS (",
        ledger_sql!(),
        ")
         SELECT ledger.owners, COUNT(*) OVER () > 1 AS ambiguous, s.id, s.session_key, s.provider, s.identity_kind,
                s.discord_token_hash, s.channel_id, s.hosted_execution, s.status,
                EXISTS (SELECT FROM session_key_aliases a
                        WHERE a.session_key = s.session_key AND a.session_id <> s.id) AS divergent,
                ARRAY(SELECT DISTINCT BTRIM(instance_id) FROM sessions
                      WHERE channel_id = $1 AND LOWER(BTRIM(provider)) = $2
                        AND BTRIM(instance_id) <> ''
                        AND COALESCE(LOWER(BTRIM(status)), '') NOT IN ('disconnected','aborted')) AS executors,
                COALESCE((SELECT jsonb_agg(jsonb_build_object('instance_id', instance_id, 'status', status,
                                'capabilities', jsonb_build_object(
                                    'intake_worker', capabilities->'intake_worker',
                                    'execution_readiness', capabilities->'execution_readiness')))
                      FROM worker_nodes
                      WHERE (last_heartbeat_at < NOW() - ($4::bigint * INTERVAL '1 second')) IS NOT TRUE
                        AND LOWER(status) = 'online'), '[]'::jsonb) AS workers
         FROM ledger LEFT JOIN sessions s ON s.channel_id = $1 AND s.provider = $2
              AND s.discord_token_hash = $3 AND s.identity_kind = 'discord_channel'
         LIMIT 1"
    );
    sqlx::query(QUERY)
        .bind(channel.get().to_string())
        .bind(provider.as_str())
        .bind(token_hash)
        .bind(worker_lease_ttl() as i64)
        .fetch_one(pool)
        .await
        .map_err(unread_owner)
}

async fn remote_session(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
    local: &str,
    active_local: bool,
    row: PgRow,
) -> io::Result<Option<String>> {
    let key: Option<String> = row.try_get("session_key").map_err(unread_owner)?;
    let hosted = if row.try_get::<bool, _>("ambiguous").map_err(unread_owner)?
        || (key.is_none()
            && row
                .try_get::<Option<i64>, _>("id")
                .map_err(unread_owner)?
                .is_some())
    {
        HostedLookup::Unknown("ambiguous session identity".into())
    } else if key.is_none() {
        HostedLookup::Missing
    } else {
        HostedLookup::from_session_row(&row)
    };
    let Json(workers): Json<Vec<serde_json::Value>> =
        row.try_get("workers").map_err(unread_owner)?;
    let hosted_local =
        crate::config::session_hosts::local_node().unwrap_or_else(|| local.to_owned());
    let mut execution_nodes = Vec::new();
    if !active_local || hosted_local != local {
        use crate::services::session_host::host_decision::HostDecision;
        let divergent: bool = row.try_get("divergent").map_err(unread_owner)?;
        let observed = match &hosted {
            _ if shared.pg_pool.as_ref().is_none_or(PgPool::is_closed) => Err("no database".into()),
            HostedLookup::Found(row)
                if !divergent && key.as_ref().is_some_and(|k| !k.trim().is_empty()) =>
            {
                Ok(Some(row.clone()))
            }
            HostedLookup::Missing => Ok(None),
            _ => Err("unresolved hosted execution".into()),
        };
        match HostDecision::from_observation(channel.get(), provider, key.as_deref(), &observed) {
            HostDecision::Hosted { execution_node, .. } => execution_nodes.push(execution_node),
            _ if !active_local => execution_nodes.extend(effective_home(channel.get())),
            _ => {}
        }
    }
    let recorded = if shared.token_hash.trim().is_empty() {
        None
    } else {
        execution_nodes_of(hosted)
    };
    match recorded {
        Some(nodes) => execution_nodes.extend(nodes),
        None if active_local => return Err(unread_owner("hosted execution unavailable")),
        None => {}
    }
    execution_nodes.retain(|node| *node != hosted_local);
    if active_local && !execution_nodes.is_empty() {
        execution_nodes.retain(|node| {
            workers
                .iter()
                .any(|worker| worker["instance_id"] == node.as_str())
        });
    }
    execution_nodes.sort_unstable();
    execution_nodes.dedup();
    if !active_local && execution_nodes.len() == 1 {
        return Ok(execution_nodes.pop());
    }
    reject_foreign_owner(&hosted_local, &execution_nodes, CLEAR_INSTRUCTION)?;
    let owner = SessionOwnerResolution::from_candidates(
        row.try_get("executors").map_err(unread_owner)?,
        local,
        std::future::ready(Ok(workers)),
        Some((provider.as_str(), false)),
    )
    .await
    .map_err(unread_owner)?;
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
    execution_nodes_of(canonical_lookup(pool, discord_token_hash, provider, channel).await)
}

fn execution_nodes_of(hosted: HostedLookup) -> Option<Vec<String>> {
    use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
    match hosted {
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

pub async fn check_settings_row_owner(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
    local: &str,
    configured_node: Option<String>,
) -> io::Result<()> {
    const INSTRUCTION: &str = "설정을 바꿔 주세요";
    let configured = reject_foreign_owner(local, configured_node.as_slice(), INSTRUCTION);
    let Some(pool) = shared.pg_pool.as_ref() else {
        return configured;
    };
    let (nodes, owner) = tokio::join!(
        recorded_execution_nodes(pool, &shared.token_hash, provider, channel),
        session_executors(pool, provider, channel, local),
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
            "컴퓨터 `{}`의 소유 기록이 남아 있어 설정을 바꾸지 않았어요.",
            instance_ids.join("`, `")
        )));
    }
    let foreign = live_foreign_owner(owner, "설정 변경을")?;
    reject_foreign_owner(local, foreign.as_slice(), INSTRUCTION)
}

fn worker_lease_ttl() -> u64 {
    crate::config::runtime_config()
        .cluster
        .lease_ttl_secs
        .max(1)
}

async fn session_executors(
    pool: &PgPool,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
    local: &str,
) -> io::Result<SessionOwnerResolution> {
    SessionOwnerResolution::executors(
        pool,
        provider.as_str(),
        &channel.get().to_string(),
        local,
        list_worker_nodes(pool, worker_lease_ttl()),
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
                "여러 컴퓨터(`{}`)의 활성 소유 기록이 충돌해 {action} 거절했어요.",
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
    let rows = sqlx::query_scalar(ledger_sql!())
        .bind(channel.get().to_string())
        .bind(provider.as_str())
        .fetch_one(pool)
        .await
        .map_err(unread_owner)?;
    classify_ledger(rows, local, instruction)
}

fn classify_ledger(
    Json(rows): Json<Vec<(String, bool)>>,
    local: &str,
    instruction: &str,
) -> io::Result<Option<String>> {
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
            "컴퓨터 `{owner}`가 맡은 채널이에요. 해당 컴퓨터에서 {instruction}."
        )));
    }
    Ok(())
}
