use super::routine_incident::Lease;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, PgPool};

pub async fn mark_card(
    pool: &PgPool,
    lease: Lease<'_>,
    started: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<bool, sqlx::Error> {
    let marked = leased_update!(
        lease,
        "session_notice = session_notice || jsonb_build_object('started', $4::timestamptz)",
        " AND status = 'processing'"
    )
    .bind(started)
    .execute(pool)
    .await?;
    Ok(marked.rows_affected() == 1)
}

pub(crate) async fn provider_rows(
    connection: &mut PgConnection,
    channel: &str,
) -> Result<Vec<PgRow>, sqlx::Error> {
    sqlx::query(
        "SELECT id, provider, provider_channels, discord_channel_id, discord_channel_alt, discord_channel_cc, discord_channel_cdx
           FROM agents
          WHERE $1 IN (BTRIM(discord_channel_id), BTRIM(discord_channel_alt),
                       BTRIM(discord_channel_cc), BTRIM(discord_channel_cdx))",
    )
    .bind(channel)
    .fetch_all(connection)
    .await
}
