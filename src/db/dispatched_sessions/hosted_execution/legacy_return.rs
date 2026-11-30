//! Offline conversion of one exact retired row to the existing legacy representation,
//! and the reads of what it, a successor or a deletion took off the row.
use super::*;
use crate::services::session_host::legacy_return::RetiredEnd;

#[cfg(any(test, feature = "test-support"))]
pub async fn return_legacy_pg_for_test(
    pool: &PgPool,
    observed: &HostedObservation,
    owner: &HostedOwner,
    old_nonce: &str,
    ended: &RetiredEnd,
) -> Result<HostedCasOutcome, HostedTransitionError> {
    return_legacy_pg(pool, observed, owner, old_nonce, ended).await
}

/// The caller must keep dcserver stopped and publish the tmux marker only after this commits.
/// The archive is one slot for this row's lifetime; a later incarnation does not overwrite it.
pub(crate) async fn return_legacy_pg(
    pool: &PgPool,
    observed: &HostedObservation,
    owner: &HostedOwner,
    old_nonce: &str,
    ended: &RetiredEnd,
) -> Result<HostedCasOutcome, HostedTransitionError> {
    let known = match &observed.record {
        HostedRecord::Known(known) if known.state == HostedState::Retired => known,
        HostedRecord::Known(known) => {
            return Err(HostedTransitionError::NotAllowed(Some(known.state)));
        }
        HostedRecord::Legacy => return Err(HostedTransitionError::NotAllowed(None)),
        HostedRecord::Unknown(_) => return Err(HostedTransitionError::UnknownRecord),
    };
    if known.owner != *owner {
        return Err(HostedTransitionError::OwnerMismatch);
    }
    if known.execution_nonce != old_nonce {
        return Err(HostedTransitionError::NonceMismatch);
    }
    if !ended.matches(known) || HostedRecord::decode(observed.raw.as_ref()) != observed.record {
        return Err(HostedTransitionError::ExpectedOverwrite);
    }
    let mut tx = pool.begin().await.map_err(database_error)?;
    // Lock before evaluating the heartbeat so a lock wait cannot leave it stale.
    sqlx::query("SELECT id FROM sessions WHERE id = $1 FOR UPDATE")
        .bind(observed.session_id)
        .execute(&mut *tx)
        .await
        .map_err(database_error)?;
    let result = sqlx::query(
        "UPDATE sessions
         SET returned_hosted_execution = hosted_execution,
             hosted_execution = NULL, status = 'idle', last_heartbeat = clock_timestamp()
         WHERE id = $1
           AND hosted_execution::TEXT IS NOT DISTINCT FROM $2::JSONB::TEXT
           AND hosted_execution->>'state' = 'retired'
           AND hosted_execution->>'execution_nonce' = $3
           AND hosted_execution->'owner' = $4::JSONB
           AND hosted_execution->'owner'->>'logical_key' = $5
           AND identity_kind = 'discord_channel'
           AND provider = $6 AND discord_token_hash = $7 AND channel_id = $8
           AND returned_hosted_execution IS NULL
           AND active_dispatch_id IS NULL AND COALESCE(active_children, 0) = 0
           AND NOT EXISTS (SELECT 1 FROM sessions child
                           WHERE child.parent_session_id = sessions.id AND child.closed_at IS NULL)",
    )
    .bind(observed.session_id)
    .bind(observed.raw.clone())
    .bind(old_nonce)
    .bind(serde_json::to_value(owner).map_err(|_| HostedTransitionError::Incomplete)?)
    .bind(&owner.logical_key)
    .bind(&owner.provider)
    .bind(&owner.discord_token_hash)
    .bind(&owner.channel_id)
    .execute(&mut *tx)
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    Ok(if result.rows_affected() == 1 {
        HostedCasOutcome::Written
    } else {
        HostedCasOutcome::Stale
    })
}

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

/// Every record of `nonce` kept when a successor, a return or a deletion took it off its row.
#[cfg(unix)]
pub async fn superseded_pg(pool: &PgPool, nonce: &str) -> Result<Vec<HostedRecord>, sqlx::Error> {
    let kept: Vec<Value> = sqlx::query_scalar(
        "SELECT hosted_execution FROM superseded_hosted_executions WHERE execution_nonce = $1",
    )
    .bind(nonce)
    .fetch_all(pool)
    .await?;
    let decode = |raw: &Value| HostedRecord::decode(Some(raw));
    Ok(kept.iter().map(decode).collect())
}

fn database_error(error: sqlx::Error) -> HostedTransitionError {
    HostedTransitionError::Database(format!("return legacy: {error}"))
}
