//! Durable custody of Discord audit metadata while the audit sink is unavailable.

use serde_json::Value;
use sqlx::PgPool;

pub struct Event<'a> {
    pub key: &'a str,
    pub entity_type: &'static str,
    pub entity_id: &'a str,
    pub action: &'static str,
    pub actor: &'a str,
    pub detail: Value,
}

/// A clear can refine its initial partial outcome. Its actor and target stay fixed.
pub async fn stage(pool: &PgPool, event: Event<'_>) -> Result<(), sqlx::Error> {
    if let Err(error) = stage_once(pool, &event).await {
        // The first statement may have committed before the connection failed.
        // Reuse the same event key so the retry cannot replace its actor or target.
        tracing::warn!(event_key = event.key, %error, "retrying Discord audit staging");
        stage_once(pool, &event).await?;
    }
    Ok(())
}

async fn stage_once(pool: &PgPool, event: &Event<'_>) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO discord_audit_pending (event_key, entity_type, entity_id, action, actor, detail)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (event_key) DO UPDATE SET detail = EXCLUDED.detail
         WHERE discord_audit_pending.action = 'reset'",
    )
    .bind(event.key)
    .bind(event.entity_type)
    .bind(event.entity_id)
    .bind(event.action)
    .bind(event.actor)
    .bind(&event.detail)
    .execute(pool)
    .await?;
    Ok(())
}

/// One bounded batch. Removing pending rows and publishing them is one transaction.
pub async fn publish_pending(pool: &PgPool, key: Option<&str>) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL lock_timeout = '1s'")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "WITH selected AS (
             SELECT event_key FROM discord_audit_pending
             WHERE ($1::text IS NULL OR event_key = $1)
             ORDER BY recorded_at, event_key LIMIT 100 FOR UPDATE SKIP LOCKED
         ), pending AS (
             DELETE FROM discord_audit_pending p USING selected s
             WHERE p.event_key = s.event_key RETURNING p.*
         )
         INSERT INTO audit_logs (discord_event_key, entity_type, entity_id, action, actor, detail, timestamp)
         SELECT event_key, entity_type, entity_id, action, actor, detail, recorded_at
         FROM pending ORDER BY recorded_at, event_key
         ON CONFLICT (discord_event_key) DO UPDATE SET detail = EXCLUDED.detail
         WHERE audit_logs.action = 'reset'",
    )
    .bind(key)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}
