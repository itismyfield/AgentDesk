use crate::domain::ids::ChannelId;
use serde_json::Value;

use crate::server::routes::AppState;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, clap::ValueEnum)]
pub(crate) enum ChannelKind {
    #[default]
    Text,
    Forum,
}

pub(crate) async fn create_forum(
    state: &AppState,
    http: &adk_discord::BotClient,
    guild: std::num::NonZeroU64,
    name: &str,
    category_id: Option<&str>,
    topic: Option<&str>,
) -> Result<Value, String> {
    let raw = category_id.ok_or("--kind forum needs --category-id")?;
    let category = raw
        .parse::<ChannelId>()
        .map_err(|err| format!("invalid category id {raw:?}: {err}"))?;
    let pool =
        (state.pg_pool.as_ref()).ok_or("--kind forum needs PostgreSQL for its create journal")?;
    let config = &state.config.discord.decisions;
    adk_discord::channels::create_forum(pool, http, config, guild, category, name, topic).await
}
