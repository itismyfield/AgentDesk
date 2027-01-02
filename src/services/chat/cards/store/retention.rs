use super::*;

pub(super) async fn cleanup_old_rows_pg(pool: &PgPool) {
    if let Err(error) = cleanup_old_rows_pg_impl(pool).await {
        tracing::debug!(error = %error, "task notification bounded retention cleanup failed");
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in crate::services::chat::cards) async fn cleanup_old_rows_pg_checked(
        pool: &PgPool,
    ) -> Result<(), String> {
        cleanup_old_rows_pg_impl(pool).await
    }
}

async fn delete_old_rows(
    pool: &PgPool,
    table: &'static str,
    ts: &'static str,
    extra: &'static str,
    days: i64,
    label: &str,
) -> Result<(), String> {
    let sql = format!(
        "DELETE FROM {table} WHERE id IN (SELECT id FROM {table} WHERE {ts} < NOW() - make_interval(days => $1::int){extra} ORDER BY {ts} ASC LIMIT $2)"
    );
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(days)
        .bind(RETENTION_DELETE_LIMIT)
        .execute(pool)
        .await
        .map_err(|error| format!("{label}: {error}"))
        .map(drop)
}

async fn cleanup_old_rows_pg_impl(pool: &PgPool) -> Result<(), String> {
    delete_old_rows(
        pool,
        "task_notification_terminal_delivery",
        "delivered_at",
        "",
        RETENTION_DAYS,
        "terminal delivery retention cleanup failed",
    )
    .await?;
    delete_old_rows(
        pool,
        "task_notification_card_state",
        "updated_at",
        " AND lease_owner IS NULL AND NOT (delivery_state = 'posting' AND post_started_at IS NOT NULL)",
        RETENTION_DAYS,
        "task card bounded retention cleanup failed",
    )
    .await?;
    delete_old_rows(
        pool,
        "task_notification_monitor_receipt",
        "observed_at",
        "",
        RETENTION_DAYS * 4,
        "Monitor receipt bounded retention cleanup failed",
    )
    .await
}
