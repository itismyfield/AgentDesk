use sqlx::PgPool;

pub async fn idle_released_turn_pg(
    pool: &PgPool,
    session_key: &str,
    provider: &str,
    turn_nonce: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE sessions SET status = 'idle'
         WHERE session_key = $1 AND provider = $2 AND active_turn_nonce = $3
           AND status IN ('turn_active', 'working')
           AND COALESCE(BTRIM(active_dispatch_id), '') = ''",
    )
    .bind(session_key)
    .bind(provider)
    .bind(turn_nonce)
    .execute(pool)
    .await?;
    Ok(())
}
