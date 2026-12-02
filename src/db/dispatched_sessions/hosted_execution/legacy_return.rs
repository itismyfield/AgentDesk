//! Reads the hosted execution archived when a session returned to legacy mode.

#[cfg(unix)]
use super::{HostedObservation, PgPool};

/// Whether `row`'s return archived the retired execution `owner` ran as `nonce` on its channel.
#[cfg(unix)]
pub async fn returned_pg(
    pool: &PgPool,
    row: &HostedObservation,
    (owner, nonce): (&str, &str),
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT hosted_execution IS NULL AND COALESCE(returned_hosted_execution @> jsonb_build_object(
             'state', 'retired', 'execution_nonce', $3::TEXT, 'owner', jsonb_build_object(
                 'logical_key', $2::TEXT, 'provider', provider,
                 'discord_token_hash', discord_token_hash, 'channel_id', channel_id)), FALSE)
         FROM sessions WHERE id = $1",
    )
    .bind(row.session_id)
    .bind(owner)
    .bind(nonce)
    .fetch_one(pool)
    .await
}
