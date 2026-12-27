use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{
    self, HostedExecution, HostedLookup, HostedLookupKey, HostedObservation, HostedRecord,
    HostedState,
};
use crate::domain::provider::ProviderKind;
use crate::services::discord::ChannelId;
use adk_runtime::services::session_host::registry;
use sqlx::PgPool;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static CURRENT_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub fn supports_recovery(provider: &ProviderKind) -> bool {
    matches!(provider, ProviderKind::Claude | ProviderKind::Codex)
}

pub fn local(
    token_hash: &str,
    record: &HostedExecution,
) -> Result<(ProviderKind, ChannelId), String> {
    let owner = local_owner(token_hash, record)?;
    if !supports_recovery(&owner.0) {
        return Err("provider has no supported session recovery".into());
    }
    Ok(owner)
}

fn local_owner(
    token_hash: &str,
    record: &HostedExecution,
) -> Result<(ProviderKind, ChannelId), String> {
    let owner = &record.owner;
    let provider = ProviderKind::from_str(&owner.provider).ok_or("provider unavailable")?;
    let channel = owner
        .channel_id
        .parse::<u64>()
        .ok()
        .filter(|id| *id != 0)
        .ok_or("channel unavailable")?;
    let node = crate::config::session_hosts::local_node().ok_or("local node unavailable")?;
    let root = crate::config::runtime_root().ok_or("runtime root unavailable")?;
    use adk_runtime::services::session_host::thread_host::{PolicyHost, parent_policy};
    let PolicyHost::Hosted { endpoint, .. } = parent_policy(channel) else {
        return Err("endpoint unavailable".into());
    };
    if owner.discord_token_hash != token_hash
        || owner.owner_node != node
        || owner.runtime_root != root.display().to_string()
        || match &record.location {
            Some(at) => {
                at.execution_node != node
                    || at.pane_id.is_empty()
                    || (record.state != HostedState::Retired
                        && !at.is_at(endpoint.location_fields(), &endpoint.session_name))
            }
            None => {
                record.state != HostedState::Retired
                    || record.expected.is_some()
                    || (!record.on_retired_host()
                        && record.launch.as_ref().is_none_or(|launch| {
                            launch.host != endpoint.host.as_str()
                                || endpoint.execution_node != node
                                || launch.endpoint_config_key != endpoint.key
                                || launch.socket_addr != endpoint.socket_path.to_string_lossy()
                        }))
            }
        }
    {
        return Err("local owner or endpoint differs".into());
    }
    Ok((provider, ChannelId::new(channel)))
}
pub(in crate::services::discord) async fn guard_child_close(
    pool: &PgPool,
    row: &HostedObservation,
) -> Result<(), String> {
    let HostedRecord::Known(record) = &row.record else {
        return Err("unknown execution".into());
    };
    let owner = &record.owner;
    let channel = owner.channel_id.parse().map_err(|_| "unknown channel")?;
    if adk_runtime::services::session_host::thread_host::hosted_parent(channel)?.is_some() {
        check_child_clear(&owner.discord_token_hash, pool, row).await?;
    }
    Ok(())
}

pub async fn check_child_clear(
    token_hash: &str,
    pool: &PgPool,
    row: &HostedObservation,
) -> Result<(), String> {
    let HostedRecord::Known(record) = &row.record else {
        return Err("child execution unknown".into());
    };
    local_owner(token_hash, record)?;
    let identity = row
        .session_key()
        .and_then(crate::domain::session_identity::SessionIdentity::parse)
        .ok_or("missing child key")?;
    if record.expected.is_none()
        || identity.token_hash.as_ref() != Some(&record.owner.discord_token_hash)
        || identity.provider_from_key.as_ref() != Some(&record.owner.provider)
        || identity.tmux_name != record.owner.logical_key
    {
        return Err("child execution lacks exact launch evidence".into());
    }
    current(pool, row).await?;
    if record.state == HostedState::Retired {
        return Ok(());
    }
    let target = registry::execution_host(record).ok_or("missing child target")?;
    tokio::task::spawn_blocking(move || target.check_child_close())
        .await
        .map_err(|error| error.to_string())??;
    current(pool, row).await
}

pub async fn current(pool: &PgPool, row: &HostedObservation) -> Result<(), String> {
    #[cfg(any(test, feature = "test-support"))]
    CURRENT_READS.with(|count| count.set(count.get() + 1));
    let HostedRecord::Known(record) = &row.record else {
        return Err("unknown record".into());
    };
    let owner = &record.owner;
    let canonical = HostedLookupKey::Canonical {
        provider: &owner.provider,
        identity: CanonicalSessionIdentity {
            kind: SessionIdentityKind::DiscordChannel,
            discord_token_hash: &owner.discord_token_hash,
            channel_id: &owner.channel_id,
        },
    };
    match hosted_execution::load_hosted_execution_pg(pool, canonical).await {
        HostedLookup::Found(current) if &current == row => {}
        HostedLookup::Found(current) if current.session_id() != row.session_id() => {
            return Err("canonical session changed".into());
        }
        HostedLookup::Found(_) => return Err("canonical execution changed".into()),
        HostedLookup::Missing => return Err("canonical execution missing".into()),
        HostedLookup::Unknown(_) => return Err("canonical execution unreadable".into()),
        HostedLookup::Conflict(_) => return Err("canonical execution conflict".into()),
    }
    let (id, key) = crate::db::dispatched_session_canonical_identity::resolve_session_row_pg(
        pool,
        None,
        Some(&owner.provider),
        Some(CanonicalSessionIdentity {
            kind: SessionIdentityKind::DiscordChannel,
            discord_token_hash: &owner.discord_token_hash,
            channel_id: &owner.channel_id,
        }),
    )
    .await
    .map_err(|e| format!("exact session key: {e:?}"))?
    .ok_or("exact session key unavailable")?;
    if id != row.session_id() {
        return Err("exact session id differs".into());
    }
    if hosted_execution::load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(&key)).await
        != HostedLookup::Found(row.clone())
    {
        return Err("exact execution changed or unreadable".into());
    }
    Ok(())
}
