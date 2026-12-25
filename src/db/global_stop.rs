use chrono::{DateTime, Utc};
use sqlx::PgPool;

#[derive(Clone, Debug, serde::Serialize, sqlx::FromRow)]
pub struct GlobalStop {
    pub stopped_at: DateTime<Utc>,
    pub reason: Option<String>,
}

pub async fn current(pool: &PgPool) -> Result<Option<GlobalStop>, sqlx::Error> {
    sqlx::query_as("SELECT stopped_at, reason FROM global_stop")
        .fetch_optional(pool)
        .await
}

pub async fn stop(pool: &PgPool, reason: Option<&str>) -> Result<(), sqlx::Error> {
    sqlx::query(
        "WITH mark AS (
             INSERT INTO global_stop (reason) VALUES ($1) ON CONFLICT DO NOTHING
         )
         SELECT pg_notify('adk_global_stop', '')",
    )
    .bind(reason)
    .execute(pool)
    .await
    .map(drop)
}

pub async fn resume(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::query(
        "WITH mark AS (DELETE FROM global_stop)
         SELECT pg_notify(topic, '')
         FROM unnest(ARRAY['adk_global_stop', 'adk_routine_due', 'adk_project_engine']) AS topic",
    )
    .execute(pool)
    .await
    .map(drop)
}
