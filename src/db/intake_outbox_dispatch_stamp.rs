use crate::db::intake_outbox_status::IntakeOutboxStatus;
use sqlx::PgPool;

pub(crate) async fn observe_status(
    pool: &PgPool,
    outbox_id: i64,
) -> Result<Option<IntakeOutboxStatus>, sqlx::Error> {
    sqlx::query_scalar("SELECT status FROM public.intake_outbox WHERE id = $1")
        .bind(outbox_id)
        .fetch_optional(pool)
        .await
}

#[cfg(test)]
#[path = "intake_outbox_dispatch_stamp/tests.rs"]
mod tests;
