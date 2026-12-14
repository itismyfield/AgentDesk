//! Only one found sessions row with no hosted record and no non-tmux marker is legacy.

use sqlx::PgPool;

use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{
    CleanupRow, HostedLookup, HostedLookupKey, HostedRecord, load_cleanup_row_pg,
    load_hosted_execution_pg,
};
pub use crate::services::session_host::herdr_host::CleanupHostRefusal;
use crate::services::session_host::herdr_host::first_non_tmux_marker;

/// Legacy rows also require every locator's marker to be absent or tmux.
pub fn cleanup_row_deletable(row: &CleanupRow) -> bool {
    row.record_deletable() && (!row.is_legacy() || first_non_tmux_marker(row).is_none())
}

/// `Ok(None)` only when no row matches; a found row must be legacy tmux.
async fn legacy_row_if_found_pg(
    pool: &PgPool,
    key: HostedLookupKey<'_>,
) -> Result<Option<i64>, CleanupHostRefusal> {
    let session_id = match load_hosted_execution_pg(pool, key).await {
        HostedLookup::Found(found) if found.record == HostedRecord::Legacy => found.session_id(),
        HostedLookup::Found(_) => return Err(CleanupHostRefusal::NotLegacyTmux),
        HostedLookup::Missing => return Ok(None),
        HostedLookup::Unknown(_) => return Err(CleanupHostRefusal::LookupFailed),
        HostedLookup::Conflict(_) => return Err(CleanupHostRefusal::RowConflict),
    };
    // The record is read again with every locator's marker, as ordinary cleanup reads it.
    match load_cleanup_row_pg(pool, session_id).await {
        Ok(Some(row)) if row.is_legacy() && cleanup_row_deletable(&row) => Ok(Some(session_id)),
        Ok(Some(_)) => Err(CleanupHostRefusal::NotLegacyTmux),
        Ok(None) => Ok(None),
        Err(_) => Err(CleanupHostRefusal::LookupFailed),
    }
}

/// Checks the channel's canonical row first; `session_key` names the tmux session only
/// after that, and its row must be the canonical one when both exist.
pub async fn confirm_legacy_tmux_channel_pg(
    pool: &PgPool,
    provider: &str,
    token_hash: &str,
    channel_id: &str,
    session_key: impl FnOnce() -> Option<String>,
) -> Result<String, CleanupHostRefusal> {
    let identity = CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: token_hash,
        channel_id,
    };
    let canonical =
        legacy_row_if_found_pg(pool, HostedLookupKey::Canonical { provider, identity }).await?;
    let session_key = session_key().ok_or(CleanupHostRefusal::RowMissing)?;
    let keyed = legacy_row_if_found_pg(pool, HostedLookupKey::SessionKey(&session_key))
        .await?
        .ok_or(CleanupHostRefusal::RowMissing)?;
    if canonical.is_some_and(|canonical| canonical != keyed) {
        return Err(CleanupHostRefusal::RowConflict);
    }
    Ok(session_key)
}
