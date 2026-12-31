mod start;
pub use start::{CanonicalInput, register_or_reuse, register_or_reuse_on_tx};

#[derive(Debug)]
pub enum WriteError {
    CasMiss,
    Fenced(String),
    Storage(sqlx::Error),
    AckUnknown(sqlx::Error),
    IdentityConflict(i64),
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CasMiss => f.write_str("receipt is not at this exact attempt"),
            Self::Fenced(message) => write!(f, "replay fence refused: {message}"),
            Self::Storage(error) => write!(f, "write failed before commit: {error}"),
            Self::AckUnknown(error) => write!(f, "commit not acknowledged: {error}"),
            Self::IdentityConflict(id) => write!(f, "receipt {id} names a different request"),
        }
    }
}

pub(super) fn refused(error: sqlx::Error) -> WriteError {
    match error.as_database_error().and_then(|db| db.constraint()) {
        Some("replay_disposition_fence") => WriteError::Fenced(error.to_string()),
        _ => WriteError::Storage(error),
    }
}

async fn commit(tx: sqlx::Transaction<'_, sqlx::Postgres>) -> Result<(), WriteError> {
    tx.commit().await.map_err(WriteError::AckUnknown)
}

pub async fn withhold_owner_loss_on_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    receipt_id: i64,
) -> Result<bool, sqlx::Error> {
    let withheld = sqlx::query(r#"UPDATE intake_outbox SET replay_disposition='withheld',
        replay_preserved=COALESCE(replay_preserved,'{}'::jsonb) || '{"reason":"owner_superseded"}'::jsonb
        WHERE id=$1 AND replay_only AND replay_disposition IN
        ('registered_not_started','started_unclassified','startup_failed_no_effect')"#)
        .bind(receipt_id).execute(&mut **tx).await?;
    Ok(withheld.rows_affected() == 1)
}

pub(crate) async fn withhold_legacy_owner_loss_on_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    delivery_id: i64,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(r#"UPDATE intake_outbox SET status='unknown',
        replay_disposition=CASE WHEN replay_disposition='classified_normal' OR replay_sources_blocked(provider,channel_id,
            COALESCE(replay_source_message_ids,ARRAY[user_msg_id]),id)
            THEN replay_disposition ELSE 'withheld' END,
        replay_source_message_ids=COALESCE(replay_source_message_ids,ARRAY[user_msg_id]),
        replay_preserved=CASE WHEN replay_disposition='withheld' THEN replay_preserved ELSE COALESCE(replay_preserved,'{}'::jsonb) || '{"reason":"owner_superseded"}'::jsonb END
        WHERE id=$1 AND NOT replay_only
        RETURNING replay_disposition IS NOT DISTINCT FROM 'withheld'"#)
        .bind(delivery_id).fetch_one(&mut **tx).await
}
