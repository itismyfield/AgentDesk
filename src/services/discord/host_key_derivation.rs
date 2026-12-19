//! Sessions-row lookup for a caller that holds no bot token hash or no channel name: every
//! hash registered for the provider, each tried under exact keys only, never a name match.

use sqlx::PgPool;

use crate::db::dispatched_session_canonical_identity::SessionIdentityConflictKind;
use crate::db::dispatched_sessions::hosted_execution::HostedLookup;
pub use crate::db::dispatched_sessions::hosted_execution::derive::derive_hosted_lookup;
pub(super) use crate::db::dispatched_sessions::hosted_execution::derive::merge_lookups;
use crate::services::provider::ProviderKind;

/// The tmux name the one `(provider, hash, channel)` row behind `hashes` records under its own
/// key, for a caller with no channel name; no row, a failed read or two rows answer instead.
pub async fn derive_channel_session_name(
    pool: &PgPool,
    hashes: &[String],
    provider: &ProviderKind,
    channel_id: u64,
) -> Result<String, HostedLookup> {
    let key = derive_channel_session_key(pool, hashes, provider, channel_id).await?;
    super::session_identity::tmux_name_from_session_key(&key)
        .ok_or_else(|| HostedLookup::Unknown(format!("row key {key} names no tmux session")))
}

/// The key of that one row, answered as [`derive_channel_session_name`] answers.
pub(super) async fn derive_channel_session_key(
    pool: &PgPool,
    hashes: &[String],
    provider: &ProviderKind,
    channel_id: u64,
) -> Result<String, HostedLookup> {
    let hashes: Vec<&String> = hashes
        .iter()
        .filter(|hash| !hash.trim().is_empty())
        .collect();
    if hashes.is_empty() {
        return Err(HostedLookup::Unknown("no registered bot hash".to_string()));
    }
    if channel_id == 0 {
        return Err(HostedLookup::Unknown("no channel id".to_string()));
    }
    let (mut rows, mut failed) = (Vec::new(), Vec::new());
    for hash in hashes {
        match super::session_locator::current_row_typed(pool, hash, provider, channel_id).await {
            Ok(Some(row)) => rows.push(row),
            Ok(None) => {}
            Err(error) => failed.push(error.conflict_kind().map_or_else(
                || HostedLookup::Unknown(format!("{error:?}")),
                HostedLookup::Conflict,
            )),
        }
    }
    let failed = merge_lookups(failed);
    if failed != HostedLookup::Missing {
        return Err(failed);
    }
    let Some((id, key)) = rows.first() else {
        return Err(HostedLookup::Missing);
    };
    if rows.iter().any(|(other, _)| other != id) {
        return Err(HostedLookup::Conflict(
            SessionIdentityConflictKind::EvidenceDivergence,
        ));
    }
    if rows.iter().any(|(_, other)| other != key) {
        return Err(HostedLookup::Unknown(
            "primary changed between candidate reads".into(),
        ));
    }
    Ok(key.clone())
}

#[cfg(any(test, feature = "test-support"))]
#[path = "host_key_derivation_test_support.rs"]
pub mod test_support;

#[cfg(test)]
#[path = "host_key_derivation_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
mod ke_session_tests;

#[cfg(test)]
mod ke_tests;
