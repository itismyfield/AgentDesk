use sqlx::PgPool;

use super::{HostedLookup, HostedLookupKey, load_hosted_execution_pg};
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityConflictKind, SessionIdentityKind,
    resolve_session_row_pg,
};
use crate::services::provider::ProviderKind;

pub fn build_namespaced_session_key(
    token_hash: &str,
    provider: &ProviderKind,
    tmux_name: &str,
) -> String {
    let hostname = crate::services::platform::session_host_label();
    format!(
        "{}/{}/{}:{}",
        provider.as_str(),
        token_hash,
        hostname,
        tmux_name
    )
}

pub async fn derive_hosted_lookup(
    pool: &PgPool,
    hashes: &[String],
    provider: &ProviderKind,
    channel_id: u64,
    tmux_name: &str,
) -> HostedLookup {
    if hashes.is_empty() {
        return HostedLookup::Unknown("no registered bot hash".to_string());
    }
    if tmux_name.trim().is_empty() {
        return HostedLookup::Unknown("empty tmux name".to_string());
    }
    let channel = channel_id.to_string();
    let mut lookups = Vec::with_capacity(hashes.len() * 2);
    for hash in hashes {
        let key = build_namespaced_session_key(hash, provider, tmux_name);
        let identity = CanonicalSessionIdentity {
            kind: SessionIdentityKind::DiscordChannel,
            discord_token_hash: hash,
            channel_id: &channel,
        };
        if let Err(error) =
            resolve_session_row_pg(pool, Some(&key), Some(provider.as_str()), Some(identity)).await
        {
            lookups.push(error.conflict_kind().map_or_else(
                || HostedLookup::Unknown(format!("{error:?}")),
                HostedLookup::Conflict,
            ));
            continue;
        }
        lookups.push(load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(&key)).await);
        let canonical = HostedLookupKey::Canonical {
            provider: provider.as_str(),
            identity,
        };
        lookups.push(load_hosted_execution_pg(pool, canonical).await);
    }
    merge_lookups(lookups)
}

pub fn merge_lookups(lookups: Vec<HostedLookup>) -> HostedLookup {
    let decisive = lookups
        .iter()
        .find(|lookup| matches!(lookup, HostedLookup::Conflict(_)))
        .or_else(|| {
            lookups
                .iter()
                .find(|lookup| matches!(lookup, HostedLookup::Unknown(_)))
        });
    if let Some(decisive) = decisive {
        return decisive.clone();
    }
    let found: Vec<_> = lookups
        .into_iter()
        .filter_map(|lookup| match lookup {
            HostedLookup::Found(observation) => Some(observation),
            _ => None,
        })
        .collect();
    let Some(first) = found.first() else {
        return HostedLookup::Missing;
    };
    if found.iter().any(|o| o.session_id() != first.session_id()) {
        return HostedLookup::Conflict(SessionIdentityConflictKind::EvidenceDivergence);
    }
    if found.iter().any(|o| o != first) {
        return HostedLookup::Unknown("record changed between candidate reads".to_string());
    }
    HostedLookup::Found(first.clone())
}
