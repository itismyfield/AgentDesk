use std::io;

use poise::serenity_prelude as serenity;

use crate::services::discord::host_defer_gate::host_decision_of;
use crate::services::discord::shared_data::SharedData;
use crate::services::provider::ProviderKind;

pub(super) async fn check_clear_owner(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: serenity::ChannelId,
) -> io::Result<()> {
    use crate::db::dispatched_session_canonical_identity::{
        CanonicalSessionIdentity, SessionIdentityKind,
    };
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, HostedRecord, load_hosted_execution_pg,
    };
    use crate::services::session_host::host_decision::{HoldReason, HostDecision};
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    if let Some(pool) = shared.pg_pool.as_ref() {
        let host = host_decision_of(shared, provider, channel.get()).await;
        if let HostDecision::Herdr { execution_node, .. } = &host {
            reject_foreign_owner(
                &local,
                std::slice::from_ref(execution_node),
                "세션을 초기화하세요",
            )?;
        }
        let channel_id = channel.get().to_string();
        let identity = CanonicalSessionIdentity {
            kind: SessionIdentityKind::DiscordChannel,
            discord_token_hash: &shared.token_hash,
            channel_id: &channel_id,
        };
        let observed = load_hosted_execution_pg(
            pool,
            HostedLookupKey::Canonical {
                provider: provider.as_str(),
                identity,
            },
        )
        .await;
        let record = match observed {
            HostedLookup::Found(row) => row.record,
            HostedLookup::Missing => HostedRecord::Legacy,
            _ => {
                tracing::warn!(channel_id = channel.get(), "clear owner record unavailable");
                return Err(io::Error::other("세션 소유 노드를 확인하지 못했어요."));
            }
        };
        match record {
            HostedRecord::Known(execution) => {
                reject_foreign_owner(&local, &[execution.owner.owner_node], "세션을 초기화하세요")?;
                if let Some(location) = execution.location {
                    reject_foreign_owner(
                        &local,
                        &[location.execution_node],
                        "세션을 초기화하세요",
                    )?;
                }
            }
            HostedRecord::Legacy
                if !matches!(
                    host,
                    HostDecision::Hold(HoldReason::Execution(_) | HoldReason::ProviderUnknown)
                ) => {}
            _ => return Err(io::Error::other("세션 소유 노드를 확인하지 못했어요.")),
        }
        check_durable_owner(
            shared,
            provider,
            channel,
            &local,
            "세션 초기화를",
            "세션을 초기화하세요",
        )
        .await?;
    }
    Ok(())
}

pub(super) async fn check_durable_owner(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    local: &str,
    action: &str,
    instruction: &str,
) -> io::Result<()> {
    if let Some(pool) = shared.pg_pool.as_ref() {
        use crate::services::cluster::intake_router_hook::{
            SessionOwnerResolution, resolve_session_owner,
        };
        let owner = resolve_session_owner(
            pool,
            provider.as_str(),
            &channel_id.get().to_string(),
            local,
            crate::config::runtime_config()
                .cluster
                .lease_ttl_secs
                .max(1),
            false,
        )
        .await
        .map_err(|error| {
            tracing::warn!(%error, "session owner lookup failed");
            io::Error::other("세션 소유 노드를 확인하지 못했어요.")
        })?;
        match owner {
            SessionOwnerResolution::NoOwner | SessionOwnerResolution::LiveLocal { .. } => {}
            SessionOwnerResolution::LiveForeign { instance_id, .. }
            | SessionOwnerResolution::LiveForeignIncompatible { instance_id, .. } => {
                reject_foreign_owner(local, &[instance_id], instruction)?;
            }
            SessionOwnerResolution::ConflictingLiveOwners { instance_ids } => {
                return Err(io::Error::other(format!(
                    "여러 노드(`{}`)의 활성 소유 기록이 충돌하여 {action} 거절합니다.",
                    instance_ids.join("`, `")
                )));
            }
            SessionOwnerResolution::StaleOwners { instance_ids } => {
                return Err(io::Error::other(format!(
                    "정리되지 않은 소유 기록(노드 `{}`)이 남아 있어 {action} 거절합니다.",
                    instance_ids.join("`, `")
                )));
            }
        }
        let owners: Vec<String> = sqlx::query_scalar(
            "SELECT owner_instance_id FROM intake_session_owners
             WHERE raw_channel_id = $1 AND provider = $2 AND status = 'active'",
        )
        .bind(channel_id.get().to_string())
        .bind(provider.as_str())
        .fetch_all(pool)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "session owner lookup failed");
            io::Error::other("세션 소유 노드를 확인하지 못했어요.")
        })?;
        reject_foreign_owner(local, &owners, instruction)?;
    }
    Ok(())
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
