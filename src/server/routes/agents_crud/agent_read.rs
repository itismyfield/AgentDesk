//! Agent read.

use super::*;
use crate::services::discord::org_schema::api_agent_identity;

pub(super) async fn list_agents_pg(pool: &sqlx::PgPool) -> Result<Vec<AgentListItem>, String> {
    let rows = crate::db::agent_read::list_agent_rows(pool).await?;
    Ok(rows.iter().map(|row| agent_row(row, None)).collect())
}

pub(super) async fn load_agent_pg(
    pool: &sqlx::PgPool,
    id: &str,
) -> Result<Option<serde_json::Value>, String> {
    let row = crate::db::agent_read::load_agent_row(pool, id).await?;
    row.as_ref()
        .map(|row| {
            let item = agent_row(row, Some(id));
            let fields = load_agent_management_fields(id, item.provider.as_deref());
            let value = serde_json::to_value(item).map_err(|error| error.to_string())?;
            Ok(attach_management_fields(value, fields))
        })
        .transpose()
}

fn agent_row(row: &PgRow, request_id: Option<&str>) -> AgentListItem {
    let text = |key: &str| row.try_get::<Option<String>, _>(key).ok().flatten();
    let number = |key: &str| row.try_get::<Option<i64>, _>(key).ok().flatten();
    let role_id = text("id");
    let id = role_id.as_deref().unwrap_or_default();
    let decoded_name = text("name");
    let name = decoded_name.as_deref().unwrap_or_default();
    let (identity_id, identity_name) = match request_id {
        Some(request_id) => (request_id, decoded_name.as_deref()),
        None => (id, Some(name)),
    };
    let provider = text("provider");
    let status = text("status");
    let (visual_status, visual_status_emoji, visual_status_code) =
        visual_status_fields(row, status.as_deref());
    let discord_channel_cdx = text("discord_channel_cdx");
    AgentListItem {
        id: id.to_owned(),
        name: name.to_owned(),
        name_ko: text("name_ko"),
        identity: api_agent_identity(identity_id, provider.as_deref(), identity_name).into(),
        cli_provider: provider.clone(),
        provider,
        avatar_emoji: text("avatar_emoji"),
        discord_channel_id: text("discord_channel_id"),
        discord_channel_alt: text("discord_channel_alt"),
        discord_channel_cc: text("discord_channel_cc"),
        discord_channel_id_codex: discord_channel_cdx.clone(),
        discord_channel_cdx,
        status,
        visual_status,
        visual_status_emoji,
        visual_status_code,
        stats_tasks_done: number("tasks_done").unwrap_or(0),
        stats_tokens: number("total_tokens").unwrap_or(0),
        sprite_number: number("sprite_number"),
        created_at: text("created_at"),
        alias: (),
        role_id,
        personality: (),
        current_task_id: text("current_task"),
        current_thread_channel_id: text("current_thread_channel_id"),
    }
}
