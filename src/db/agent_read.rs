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

pub async fn last_talk_rows(
    pool: &PgPool,
    ids: &[&str],
) -> Result<Vec<sqlx::postgres::PgRow>, sqlx::Error> {
    sqlx::query(
        r#"WITH records AS (
            SELECT st.id, st.created_at, NULLIF(BTRIM(st.agent_id), '') AS direct_owner,
                   st.channel_id, st.session_key,
                   num_nonnulls(st.session_key, st.channel_id, st.agent_id, st.provider, st.duration_ms) = 0 AS use_turn,
                   CASE WHEN a.turn_id IS NULL THEN t.agent_id ELSE a.agent_id END AS turn_owner,
                   COALESCE(a.thread_id, a.channel_id, t.thread_id, t.channel_id) AS turn_channel,
                   CASE WHEN a.turn_id IS NULL THEN t.session_key ELSE a.session_key END AS turn_session
              FROM session_transcripts st
              LEFT JOIN turns t USING (turn_id)
              LEFT JOIN turns_archive a USING (turn_id)
             WHERE st.dispatch_id IS NULL AND t.dispatch_id IS NULL AND a.dispatch_id IS NULL AND st.created_at IS NOT NULL
               AND (st.assistant_message <> '' OR st.user_message <> '')
               AND NOT EXISTS (
                   SELECT FROM unnest(t.consumed_origin_ids || a.consumed_origin_ids) origin
                    WHERE origin LIKE ANY (ARRAY['decision:%','decision-result:%','routine:%','dlg:ref:%'])
                       OR origin ~ '^dlg:[0-9]+:'
               )
        ), eligible AS (
            SELECT COALESCE(r.direct_owner, NULLIF(BTRIM(r.turn_owner), ''), NULLIF(BTRIM(s.agent_id), '')) AS owner,
                   r.id, CASE WHEN r.use_turn THEN r.turn_channel ELSE r.channel_id END AS channel_id, r.created_at
              FROM records r
              LEFT JOIN sessions s ON s.session_key = CASE WHEN r.use_turn THEN r.turn_session ELSE r.session_key END
        ), latest AS (
            SELECT DISTINCT ON (owner) owner, id, channel_id, created_at FROM eligible
             WHERE owner = ANY($1) AND NULLIF(BTRIM(channel_id), '') IS NOT NULL
             ORDER BY owner, created_at DESC, id DESC
        )
        SELECT l.owner, l.channel_id, l.created_at,
               CASE WHEN st.assistant_message <> '' THEN 'assistant' ELSE 'user' END AS role,
               LEFT(COALESCE(NULLIF(st.assistant_message, ''), st.user_message), 200) AS preview
          FROM latest l JOIN session_transcripts st USING (id)"#,
    )
    .bind(ids)
    .fetch_all(pool)
    .await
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
