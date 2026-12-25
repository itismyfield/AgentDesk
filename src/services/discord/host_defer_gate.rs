use super::SharedData;
use crate::services::provider::ProviderKind;
use crate::services::session_host::host_decision::{HostDecision, host_decision};

pub async fn host_decision_of(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: u64,
) -> HostDecision {
    let pool = shared.pg_pool.as_ref();
    let token = Some(shared.token_hash.as_str());
    host_decision(pool, token, Some(provider), channel_id).await
}

pub async fn nameless_channel_deferred(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: u64,
) -> bool {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, HostedRecord, load_hosted_execution_pg,
    };
    let Some(pool) = shared.pg_pool.as_ref() else {
        return true;
    };
    let mut hashes = match shared.health_registry() {
        Some(registry) => registry.registered_token_hashes(provider).await,
        None => Vec::new(),
    };
    hashes.push(shared.token_hash.clone());
    hashes.sort();
    hashes.dedup();
    match super::host_key_derivation::derive_channel_session_key(pool, &hashes, provider, channel)
        .await
    {
        Ok(key) => {
            !matches!(load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(&key)).await,
            HostedLookup::Found(row) if matches!(row.record, HostedRecord::Legacy))
        }
        Err(HostedLookup::Missing) => false,
        Err(_) => true,
    }
}

#[cfg(all(any(test, feature = "test-support"), unix))]
#[path = "host_defer_gate_fixture_test_support.rs"]
pub mod tests;
