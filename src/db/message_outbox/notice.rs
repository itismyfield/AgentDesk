use sqlx::PgConnection;
use sqlx::postgres::PgRow;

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
