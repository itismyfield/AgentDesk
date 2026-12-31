use sqlx::PgConnection;
use sqlx::postgres::PgRow;

pub(crate) async fn provider_rows(
    connection: &mut PgConnection,
    channel: &str,
) -> Result<Vec<PgRow>, sqlx::Error> {
    sqlx::query(
        "SELECT COALESCE(k.value::jsonb->>'provider',a.provider) AS provider,a.discord_channel_id
           FROM agents a LEFT JOIN kv_meta k ON k.setting_name='channel_ai' AND k.scope_key=a.discord_channel_id
          WHERE a.discord_channel_id=$1",
    )
    .bind(channel)
    .fetch_all(connection)
    .await
}
