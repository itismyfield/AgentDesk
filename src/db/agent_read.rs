use sqlx::PgPool;

macro_rules! agent_rows_query {
    ($clause:literal) => {
        concat!(
            "
        SELECT a.id, a.name, a.name_ko, a.provider, COALESCE(choice.provider, a.provider) AS cli_provider, a.provider_channels, a.avatar_emoji,
               a.discord_channel_id, a.discord_channel_alt, a.discord_channel_cc, a.discord_channel_cdx,
               a.status, a.sprite_number, a.created_at::text AS created_at,
               (SELECT COUNT(DISTINCT kc.id)::BIGINT FROM kanban_cards kc WHERE kc.assigned_agent_id = a.id AND kc.status = 'done') AS tasks_done,
               (SELECT COALESCE(SUM(s.tokens), 0)::BIGINT FROM sessions s WHERE s.agent_id = a.id) AS total_tokens,
               NULL::TEXT AS current_task,
               (SELECT s.thread_channel_id
                  FROM sessions s
                 WHERE s.agent_id = a.id
                   AND s.status IN ('turn_active', 'awaiting_bg', 'working')
                 ORDER BY s.last_heartbeat DESC NULLS LAST, s.id DESC
                 LIMIT 1) AS current_thread_channel_id,
               cur.status AS current_session_status,
               cur.runtime_channel_id,
               cur.active_children AS current_active_children
          FROM agents a ", crate::db::agents::agent_ai_join!(), "
          LEFT JOIN LATERAL (
                SELECT s.status, COALESCE(s.thread_channel_id::text, s.channel_id) AS runtime_channel_id, COALESCE(s.active_children, 0) AS active_children
                  FROM sessions s
                 WHERE s.agent_id = a.id
                 ORDER BY CASE WHEN s.status IN ('turn_active', 'awaiting_bg', 'working') THEN 0 ELSE 1 END,
                          s.last_heartbeat DESC NULLS LAST, s.created_at DESC NULLS LAST, s.id DESC
                 LIMIT 1
          ) cur ON TRUE
         ",
            $clause
        )
    };
}

pub fn directory_entry<'a>(
    row: &'a sqlx::postgres::PgRow,
    config: Option<&'a crate::config::Config>,
) -> Option<(&'a str, &'a [String])> {
    use crate::config::channel_snowflake;
    use sqlx::Row;
    let config = config?;
    let text = |column: &str| row.try_get::<&str, _>(column).ok();
    let id = text("id")?;
    for column in [
        "discord_channel_id",
        "discord_channel_alt",
        "discord_channel_cc",
        "discord_channel_cdx",
    ] {
        let channel = text(column).and_then(channel_snowflake).unwrap_or_default();
        if config.secretary_scope(channel, Some(id)).is_some() {
            return None;
        }
    }
    config
        .agents
        .iter()
        .find(|agent| agent.id == id)
        .filter(|agent| agent.peer_directory)
        .map(|agent| (id, agent.peer_keywords.as_slice()))
}

pub async fn list_agent_rows(pool: &sqlx::PgPool) -> Result<Vec<sqlx::postgres::PgRow>, String> {
    sqlx::query(agent_rows_query!("ORDER BY a.id"))
        .fetch_all(pool)
        .await
        .map_err(|error| format!("query agents: {error}"))
}

pub async fn load_agent_row(
    pool: &sqlx::PgPool,
    id: &str,
) -> Result<Option<sqlx::postgres::PgRow>, String> {
    sqlx::query(agent_rows_query!("WHERE a.id = $1"))
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(|error| format!("load agent {id}: {error}"))
}

pub async fn list_open_session_rows(
    pool: &PgPool,
) -> Result<Vec<sqlx::postgres::PgRow>, sqlx::Error> {
    sqlx::query(
        "SELECT id, session_key, instance_id, agent_id, provider, status, channel_id, COALESCE(thread_channel_id::text, channel_id) AS runtime_channel_id,
                model, tokens, cwd, to_char(last_heartbeat, 'YYYY-MM-DD HH24:MI:SS') AS last_heartbeat
         FROM sessions
         WHERE status IN ('connected', 'turn_active', 'awaiting_bg', 'awaiting_user', 'idle', 'working')
           AND closed_at IS NULL
         ORDER BY id",
    )
    .fetch_all(pool)
    .await
}
