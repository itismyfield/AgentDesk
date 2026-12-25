use sqlx::PgPool;

pub(super) async fn load(pool: &PgPool, key: &str) -> Result<Option<String>, String> {
    sqlx::query_scalar("SELECT value FROM kv_meta WHERE key = $1")
        .bind(key)
        .fetch_optional(pool)
        .await
        .map_err(|error| error.to_string())
}

pub(super) async fn change(
    pool: &PgPool,
    key: &str,
    next: impl FnOnce(Option<String>) -> Result<Option<String>, String>,
) -> Result<(), String> {
    let text = |error: sqlx::Error| error.to_string();
    let mut tx = pool.begin().await.map_err(text)?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(key)
        .execute(&mut *tx)
        .await
        .map_err(text)?;
    let saved = sqlx::query_scalar("SELECT value FROM kv_meta WHERE key = $1 FOR UPDATE")
        .bind(key)
        .fetch_optional(&mut *tx)
        .await
        .map_err(text)?;
    if let Some(value) = next(saved)? {
        sqlx::query(
            "INSERT INTO kv_meta (key, value) VALUES ($1, $2)
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
        )
        .bind(key)
        .bind(value)
        .execute(&mut *tx)
        .await
        .map_err(text)?;
    }
    tx.commit().await.map_err(text)
}
