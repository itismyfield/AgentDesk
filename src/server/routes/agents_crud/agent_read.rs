//! Agent read.

use super::*;
use crate::services::discord::org_schema::api_agent_identity;

pub(super) async fn list_agents_pg(pool: &sqlx::PgPool) -> Result<Vec<serde_json::Value>, String> {
    let rows = crate::db::agent_read::list_agent_rows(pool).await?;
    Ok(rows.iter().map(|row| agent_row_json(row, None)).collect())
}

pub(super) async fn load_agent_pg(
    pool: &sqlx::PgPool,
    id: &str,
) -> Result<Option<serde_json::Value>, String> {
    let row = crate::db::agent_read::load_agent_row(pool, id).await?;
    Ok(row.as_ref().map(|row| agent_row_json(row, Some(id))))
}

fn agent_row_json(row: &PgRow, request_id: Option<&str>) -> Value {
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
    let agent = json!({
        "id": id,
        "name": name,
        "name_ko": text("name_ko"),
        "provider": provider,
        "cli_provider": provider,
        "identity": api_agent_identity(identity_id, provider.as_deref(), identity_name),
        "avatar_emoji": text("avatar_emoji"),
        "discord_channel_id": text("discord_channel_id"),
        "discord_channel_alt": text("discord_channel_alt"),
        "discord_channel_cc": text("discord_channel_cc"),
        "discord_channel_cdx": discord_channel_cdx,
        "discord_channel_id_codex": discord_channel_cdx,
        "status": status,
        "visual_status": visual_status,
        "visual_status_emoji": visual_status_emoji,
        "visual_status_code": visual_status_code,
        "stats_tasks_done": number("tasks_done").unwrap_or(0),
        "stats_tokens": number("total_tokens").unwrap_or(0),
        "sprite_number": number("sprite_number"),
        "created_at": text("created_at"),
        "alias": Value::Null,
        "role_id": role_id,
        "personality": Value::Null,
        "current_task_id": text("current_task"),
        "current_thread_channel_id": text("current_thread_channel_id"),
        "pipeline_config": parse_pipeline_config_json(text("pipeline_config")),
    });
    match request_id {
        Some(id) => {
            attach_management_fields(agent, load_agent_management_fields(id, provider.as_deref()))
        }
        None => agent,
    }
}
