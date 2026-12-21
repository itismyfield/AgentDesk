use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{
    self, HostedExecution, HostedLookup, HostedLookupKey, HostedObservation, HostedRecord,
    HostedState,
};
use crate::services::discord::ChannelId;
use crate::services::provider::ProviderKind;
use adk_runtime::services::session_host::herdr_endpoints;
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
    let owner = &record.owner;
    let provider = ProviderKind::from_str(&owner.provider).ok_or("provider unavailable")?;
    if !supports_recovery(&provider) {
        return Err("provider has no supported Herdr recovery".into());
    }
    let channel = owner
        .channel_id
        .parse::<u64>()
        .ok()
        .filter(|id| *id != 0)
        .ok_or("channel unavailable")?;
    let node = crate::config::session_hosts::local_node().ok_or("local node unavailable")?;
    let root = crate::config::runtime_root().ok_or("runtime root unavailable")?;
    use adk_runtime::services::session_host::thread_host::{PolicyHost, parent_policy};
    let PolicyHost::Herdr { endpoint, .. } = parent_policy(channel) else {
        return Err("endpoint unavailable".into());
    };
    if owner.discord_token_hash != token_hash
        || owner.owner_node != node
        || owner.runtime_root != root.display().to_string()
        || record.location.as_ref().is_none_or(|at| {
            at.host != "herdr"
                || at.execution_node != node
                || endpoint.execution_node != node
                || at.endpoint_config_key != endpoint.key
                || std::path::Path::new(&at.socket_addr) != endpoint.socket_path
                || at.named_session != endpoint.herdr_session
                || at.pane_id.is_empty()
        })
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
    if let Some(parent) = adk_runtime::services::session_host::thread_host::herdr_parent(channel)? {
        check_child_clear(&owner.discord_token_hash, pool, row, parent).await?;
    }
    Ok(())
}

pub async fn check_child_clear(
    token_hash: &str,
    pool: &PgPool,
    row: &HostedObservation,
    parent: u64,
) -> Result<(), String> {
    use crate::services::herdr_launch::{HerdrLaunchEndpoint, parent_execution};
    let HostedRecord::Known(record) = &row.record else {
        return Err("child execution unknown".into());
    };
    local(token_hash, record)?;
    let identity = row
        .session_key()
        .and_then(crate::domain::session_identity::SessionIdentity::parse)
        .ok_or("missing child key")?;
    if record.expected.is_none()
        || record.state == HostedState::Pending
        || identity.token_hash.as_ref() != Some(&record.owner.discord_token_hash)
        || identity.provider_from_key.as_ref() != Some(&record.owner.provider)
        || identity.tmux_name != record.owner.logical_key
    {
        return Err("child execution lacks exact bound evidence".into());
    }
    current(pool, row).await?;
    if record.state == HostedState::Retired {
        return Ok(());
    }
    let at = record.location.as_ref().ok_or("missing child pane")?;
    let endpoint = HerdrLaunchEndpoint {
        execution_node: at.execution_node.clone(),
        config_key: at.endpoint_config_key.clone(),
        socket_addr: at.socket_addr.clone(),
        herdr_session: at.named_session.clone(),
    };
    let owner = parent_execution(pool, &record.owner, &endpoint, parent).await?;
    if owner.as_ref().is_some_and(|owner| {
        owner.execution_nonce == record.execution_nonce
            || owner.owner.logical_key == record.owner.logical_key
    }) {
        return Err("child execution aliases parent".into());
    }
    let pane = owner.and_then(|owner| owner.location).map(|at| at.pane_id);
    let target = herdr_endpoints()
        .target(record)
        .ok_or("missing child target")?;
    tokio::task::spawn_blocking(move || target.check_child_close(pane.as_deref()))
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
