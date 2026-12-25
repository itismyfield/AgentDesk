use sqlx::{PgPool, Postgres, pool::PoolConnection};

const MIGRATION_LOCK_TIMEOUT: &str = "10s";
const MIGRATION_STATEMENT_TIMEOUT: &str = "10min";

pub(super) async fn acquire(pool: &PgPool) -> sqlx::Result<PoolConnection<Postgres>> {
    let mut connection = pool.acquire().await?;
    connection.close_on_drop();
    sqlx::query(
        "SELECT set_config('lock_timeout', $1, false), set_config('statement_timeout', $2, false)",
    )
    .bind(MIGRATION_LOCK_TIMEOUT)
    .bind(MIGRATION_STATEMENT_TIMEOUT)
    .execute(&mut *connection)
    .await?;
    Ok(connection)
}
