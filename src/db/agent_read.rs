//! Database models for the agent management views.
//! HTTP response shaping and runtime identity resolution belong to callers.

use sqlx::{PgPool, Postgres, QueryBuilder};

use super::search::{SearchRow, search_rows};

pub async fn search_agents(pool: &PgPool, term: &str) -> Result<Vec<SearchRow>, sqlx::Error> {
    search_rows(
        pool,
        term,
        "SELECT id, name AS title, name_ko AS alternate_title, status,
                NULL::text AS repo, NULL::bigint AS number
         FROM agents",
    )
    .await
}

macro_rules! agent_rows_query {
    ($clause:literal) => {
        concat!(
            "
        SELECT a.id, a.name, a.name_ko, a.provider, a.avatar_emoji,
               a.discord_channel_id, a.discord_channel_alt, a.discord_channel_cc, a.discord_channel_cdx,
               a.status, a.sprite_number, a.created_at::text AS created_at,
               (SELECT COUNT(DISTINCT kc.id)::BIGINT FROM kanban_cards kc WHERE kc.assigned_agent_id = a.id AND kc.status = 'done') AS tasks_done,
               (SELECT COALESCE(SUM(s.tokens), 0)::BIGINT FROM sessions s WHERE s.agent_id = a.id) AS total_tokens,
               (SELECT td2.id
                  FROM task_dispatches td2
                  JOIN kanban_cards kc ON kc.latest_dispatch_id = td2.id
                 WHERE td2.to_agent_id = a.id
                   AND kc.status = 'in_progress'
                 ORDER BY td2.created_at DESC NULLS LAST, td2.id DESC
                 LIMIT 1) AS current_task,
               (SELECT s.thread_channel_id
                  FROM sessions s
                 WHERE s.agent_id = a.id
                   AND s.status IN ('turn_active', 'awaiting_bg', 'working')
                 ORDER BY s.last_heartbeat DESC NULLS LAST, s.id DESC
                 LIMIT 1) AS current_thread_channel_id,
               cur.status AS current_session_status,
               cur.last_tool_at AS current_last_tool_at,
               cur.active_children AS current_active_children
          FROM agents a
          LEFT JOIN LATERAL (
                SELECT s.status, s.last_tool_at, COALESCE(s.active_children, 0) AS active_children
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

#[derive(Debug, Default, PartialEq, Eq)]
pub struct AgentChannelColumns {
    pub id: Option<String>,
    pub alt: Option<String>,
    pub cc: Option<String>,
    pub cdx: Option<String>,
}

fn non_blank(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

impl AgentChannelColumns {
    // New columns (_cc, _cdx) are authoritative; legacy (_id, _alt) are mirrors.
    pub fn mirrored(
        id: Option<String>,
        alt: Option<String>,
        cc: Option<String>,
        cdx: Option<String>,
    ) -> Self {
        let cc = non_blank(cc).or_else(|| non_blank(id));
        let cdx = non_blank(cdx).or_else(|| non_blank(alt));
        Self {
            id: cc.clone(),
            alt: cdx.clone(),
            cc,
            cdx,
        }
    }

    pub fn for_provider(provider: &str, channel: &str) -> Self {
        let channel = Some(channel.to_string());
        match provider {
            "claude" => Self::mirrored(None, None, channel, None),
            "codex" => Self::mirrored(None, None, None, channel),
            _ => Self {
                id: channel,
                ..Self::default()
            },
        }
    }
}

pub struct NewAgentRow<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub name_ko: Option<&'a str>,
    pub provider: Option<&'a str>,
    pub avatar_emoji: Option<&'a str>,
    pub channels: AgentChannelColumns,
}

pub async fn insert_agent_row(pool: &PgPool, row: &NewAgentRow<'_>) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO agents (
            id, name, name_ko, provider, avatar_emoji,
            discord_channel_id, discord_channel_alt, discord_channel_cc, discord_channel_cdx
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(row.id)
    .bind(row.name)
    .bind(row.name_ko)
    .bind(row.provider)
    .bind(row.avatar_emoji)
    .bind(&row.channels.id)
    .bind(&row.channels.alt)
    .bind(&row.channels.cc)
    .bind(&row.channels.cdx)
    .execute(pool)
    .await
    .map(drop)
}

pub async fn seed_agent_row(
    pool: &PgPool,
    id: &str,
    provider: &str,
    channel: &str,
) -> Result<(), String> {
    let row = NewAgentRow {
        id,
        name: id,
        name_ko: None,
        provider: Some(provider),
        avatar_emoji: None,
        channels: AgentChannelColumns::for_provider(provider, channel),
    };
    insert_agent_row(pool, &row)
        .await
        .map_err(|error| format!("insert agent: {error}"))
}

pub fn is_duplicate_agent(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .is_some_and(|error| error.is_unique_violation())
}

pub enum AgentColumnValue {
    Text(Option<String>),
    Integer(i64),
}

pub async fn update_agent_columns(
    pool: &PgPool,
    id: &str,
    columns: Vec<(&'static str, AgentColumnValue)>,
) -> Result<bool, sqlx::Error> {
    let mut builder = QueryBuilder::<Postgres>::new("UPDATE agents SET ");
    let mut separated = builder.separated(", ");
    for (column, value) in columns {
        separated.push(format!("{column} = "));
        match value {
            AgentColumnValue::Text(value) => separated.push_bind_unseparated(value),
            AgentColumnValue::Integer(value) => separated.push_bind_unseparated(value),
        };
    }
    separated.push("updated_at = NOW()");
    builder.push(" WHERE id = ").push_bind(id);
    let result = builder.build().execute(pool).await?;
    Ok(result.rows_affected() > 0)
}

pub async fn update_duplicate_agent_metadata(
    pool: &PgPool,
    id: &str,
    name: &str,
    name_ko: Option<&str>,
    avatar_emoji: Option<&str>,
) -> Result<(), String> {
    let text = |value: Option<&str>| AgentColumnValue::Text(value.map(str::to_string));
    let columns = vec![
        ("name", text(Some(name))),
        ("name_ko", text(name_ko)),
        ("avatar_emoji", text(avatar_emoji)),
    ];
    update_agent_columns(pool, id, columns)
        .await
        .map(drop)
        .map_err(|error| format!("update duplicate metadata: {error}"))
}

pub async fn delete_agent_row(pool: &PgPool, id: &str) -> Result<bool, sqlx::Error> {
    let result = sqlx::query("DELETE FROM agents WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() > 0)
}

pub async fn list_open_session_rows(
    pool: &PgPool,
) -> Result<Vec<sqlx::postgres::PgRow>, sqlx::Error> {
    sqlx::query(
        "SELECT id, session_key, instance_id, agent_id, provider, status, active_dispatch_id, channel_id,
                model, tokens, cwd, to_char(last_heartbeat, 'YYYY-MM-DD HH24:MI:SS') AS last_heartbeat
         FROM sessions
         WHERE status IN ('connected', 'turn_active', 'awaiting_bg', 'awaiting_user', 'idle', 'working')
           AND closed_at IS NULL
         ORDER BY id",
    )
    .fetch_all(pool)
    .await
}
