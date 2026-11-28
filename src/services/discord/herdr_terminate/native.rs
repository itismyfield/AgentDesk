use super::{ExecutionEnd, execution_end};
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedLookupKey, HostedRecord, HostedState, load_hosted_execution_pg,
};
use crate::services::cluster::intake_router_hook::owner_record::native::NativeRecord;
use crate::services::session_host::{NativeEnd, herdr_endpoints};
use sqlx::PgPool;

/// Maps the existing exact hosted execution read without acquiring termination authority.
pub(crate) async fn herdr_native_end(
    pool: &PgPool,
    token: &str,
    native: &NativeRecord,
) -> NativeEnd {
    let key = HostedLookupKey::Canonical {
        provider: native.identity.provider(),
        identity: CanonicalSessionIdentity {
            kind: SessionIdentityKind::DiscordChannel,
            discord_token_hash: token,
            channel_id: native.identity.raw_channel_id(),
        },
    };
    let HostedLookup::Found(row) = load_hosted_execution_pg(pool, key).await else {
        return NativeEnd::Unknown;
    };
    let HostedRecord::Known(record) = row.record else {
        return NativeEnd::Unknown;
    };
    if record.execution_nonce != native.nonce
        || record.owner.logical_key != native.owner
        || record.owner.runtime_root != native.root
        || record.owner.owner_node != native.executor
        || record
            .location
            .as_ref()
            .is_some_and(|at| at.execution_node != native.executor)
    {
        return NativeEnd::Unknown;
    }
    if record.state == HostedState::Retired {
        return NativeEnd::Ended;
    }
    let Some(target) = herdr_endpoints().target(&record) else {
        return NativeEnd::Unknown;
    };
    match execution_end(target.clone(), record).await {
        ExecutionEnd::Ended => NativeEnd::Ended,
        ExecutionEnd::ProviderAlive => NativeEnd::Live,
        ExecutionEnd::Unconfirmed => {
            match tokio::task::spawn_blocking(move || target.execution_confirmed()).await {
                Ok(true) => NativeEnd::Live,
                _ => NativeEnd::Unknown,
            }
        }
    }
}
