use axum::http::HeaderMap;
use chrono::{DateTime, Utc};
use sqlx::PgPool;

use super::serialization::{
    AgentSkillView, AgentTimelineDetail, AgentTimelineEvent, DispatchedSessionView,
};
use crate::services::session_activity::SessionActivityResolver;
use adk_runtime::services::analytics::routing_audit;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AgentDiagSession {
    pub session_key: String,
    pub agent_id: Option<String>,
    pub agent_name: Option<String>,
    pub provider: Option<String>,
    pub status: Option<String>,
    pub last_tool_at: Option<DateTime<Utc>>,
    pub active_children: i32,
    pub thread_channel_id: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub cwd: Option<String>,
    pub provider_session_id: Option<String>,
}

#[derive(Debug)]
pub enum AgentQueryLookupError {
    AgentNotFound,
    Query(sqlx::Error),
}

impl From<sqlx::Error> for AgentQueryLookupError {
    fn from(error: sqlx::Error) -> Self {
        Self::Query(error)
    }
}

#[derive(Debug, Clone, Default, sqlx::FromRow)]
struct AgentDispatchedSessionRow {
    id: i64,
    session_key: Option<String>,
    agent_id: Option<String>,
    provider: Option<String>,
    #[sqlx(rename = "status")]
    raw_status: Option<String>,
    active_dispatch_id: Option<String>,
    model: Option<String>,
    tokens: i64,
    cwd: Option<String>,
    last_heartbeat: Option<DateTime<Utc>>,
    thread_channel_id: Option<String>,
    kanban_card_id: Option<String>,
}

pub(super) fn pg_timestamp_to_rfc3339(value: Option<DateTime<Utc>>) -> Option<String> {
    value.map(|value| value.to_rfc3339())
}

pub async fn agent_exists_pg(pool: &PgPool, id: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agents WHERE id = $1)")
        .bind(id)
        .fetch_one(pool)
        .await
}

pub async fn resolve_requesting_agent_id_with_pg(
    pool: &PgPool,
    headers: &HeaderMap,
) -> Option<String> {
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    if let Some(agent_id) = header("x-agent-id") {
        return crate::db::agents::resolve_existing_agent_id_with_pg(pool, agent_id)
            .await
            .or_else(|| Some(agent_id.to_string()));
    }
    let channel_id = header("x-channel-id")?;
    crate::db::agents::resolve_agent_id_from_channel_id_with_pg(pool, channel_id).await
}

pub async fn find_diag_session_pg(
    pool: &PgPool,
    identifier: &str,
) -> Result<Option<AgentDiagSession>, sqlx::Error> {
    let identifier = identifier.trim();
    if identifier.is_empty() {
        return Ok(None);
    }

    sqlx::query_as(
        "SELECT COALESCE(s.session_key, '') AS session_key,
                s.agent_id,
                a.name AS agent_name,
                s.provider,
                s.status,
                s.last_tool_at,
                COALESCE(s.active_children, 0) AS active_children,
                s.thread_channel_id::TEXT AS thread_channel_id,
                s.created_at,
                s.cwd,
                COALESCE(s.raw_provider_session_id, s.claude_session_id) AS provider_session_id
           FROM sessions s
           LEFT JOIN agents a ON a.id = s.agent_id
          WHERE s.agent_id = $1
             OR s.thread_channel_id::TEXT = $1
             OR a.discord_channel_id = $1
             OR a.discord_channel_alt = $1
             OR a.discord_channel_cc = $1
             OR a.discord_channel_cdx = $1
          ORDER BY CASE
                       WHEN s.thread_channel_id::TEXT = $1 THEN 0
                       WHEN s.provider = 'claude' AND a.discord_channel_cc = $1 THEN 1
                       WHEN s.provider = 'codex' AND a.discord_channel_cdx = $1 THEN 1
                       WHEN a.discord_channel_id = $1 OR a.discord_channel_alt = $1 THEN 2
                       WHEN a.discord_channel_cc = $1 OR a.discord_channel_cdx = $1 THEN 3
                       ELSE 4
                   END,
                   CASE
                       WHEN s.status IN ('turn_active', 'working') THEN 0
                       WHEN s.status = 'awaiting_bg' THEN 1
                       ELSE 2
                   END,
                   s.last_heartbeat DESC NULLS LAST,
                   s.last_tool_at DESC NULLS LAST,
                   s.created_at DESC NULLS LAST,
                   s.id DESC
          LIMIT 1",
    )
    .bind(identifier)
    .fetch_optional(pool)
    .await
}

pub async fn list_agent_skills_pg(
    pool: &PgPool,
    agent_id: &str,
) -> Result<Vec<AgentSkillView>, sqlx::Error> {
    let rows = sqlx::query_as::<_, (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<DateTime<Utc>>,
    )>(
        "SELECT DISTINCT s.id, s.name, s.description, s.source_path, s.trigger_patterns, s.updated_at
         FROM skills s
         INNER JOIN skill_usage su ON su.skill_id = s.id
         WHERE su.agent_id = $1
         ORDER BY s.id",
    )
    .bind(agent_id)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(
            |(id, name, description, source_path, trigger_patterns, updated_at)| AgentSkillView {
                id,
                name,
                description,
                source_path,
                trigger_patterns,
                updated_at: pg_timestamp_to_rfc3339(updated_at),
            },
        )
        .collect())
}

pub async fn load_agent_dispatched_sessions_pg(
    pool: &PgPool,
    agent_id: &str,
    guild_id: Option<&str>,
) -> Result<Vec<DispatchedSessionView>, AgentQueryLookupError> {
    if !agent_exists_pg(pool, agent_id).await? {
        return Err(AgentQueryLookupError::AgentNotFound);
    }
    let rows = sqlx::query_as(
        "SELECT s.id, s.session_key, s.agent_id, s.provider, s.status, s.active_dispatch_id,
                s.model, COALESCE(s.tokens, 0) AS tokens, s.cwd, s.last_heartbeat, s.thread_channel_id,
                td.kanban_card_id AS kanban_card_id
         FROM sessions s
         LEFT JOIN task_dispatches td ON td.id = s.active_dispatch_id
         WHERE s.agent_id = $1
         ORDER BY COALESCE(s.last_heartbeat, s.created_at) DESC NULLS LAST, s.id DESC",
    )
    .bind(agent_id)
    .fetch_all(pool)
    .await?;
    Ok(build_agent_dispatched_sessions(rows, guild_id))
}

fn build_agent_dispatched_sessions(
    rows: Vec<AgentDispatchedSessionRow>,
    guild_id: Option<&str>,
) -> Vec<DispatchedSessionView> {
    let guild_id = guild_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut resolver = SessionActivityResolver::new();
    let resolved = rows
        .into_iter()
        .map(|row| {
            let last_heartbeat = pg_timestamp_to_rfc3339(row.last_heartbeat);
            let effective = resolver.resolve(
                row.session_key.as_deref(),
                row.raw_status.as_deref(),
                row.active_dispatch_id.as_deref(),
                last_heartbeat.as_deref(),
            );
            let (channel_web_url, channel_deeplink_url) =
                build_channel_deeplinks(row.thread_channel_id.as_deref(), guild_id.as_deref());
            DispatchedSessionView {
                id: row.id,
                session_key: row.session_key,
                agent_id: row.agent_id,
                provider: row.provider,
                status: effective.status.to_string(),
                active_dispatch_id: effective.active_dispatch_id,
                model: row.model,
                tokens: row.tokens,
                cwd: row.cwd,
                last_heartbeat,
                channel_id: row.thread_channel_id.clone(),
                thread_id: row.thread_channel_id.clone(),
                thread_channel_id: row.thread_channel_id,
                guild_id: guild_id.clone(),
                deeplink_url: channel_web_url.clone(),
                thread_deeplink_url: channel_deeplink_url.clone(),
                channel_web_url,
                channel_deeplink_url,
                kanban_card_id: row.kanban_card_id,
            }
        })
        .collect();
    dedup_dispatched_sessions(resolved)
}

pub fn dedup_dispatched_sessions(
    resolved: Vec<DispatchedSessionView>,
) -> Vec<DispatchedSessionView> {
    fn effective_priority(value: &DispatchedSessionView) -> u8 {
        match value.status.as_str() {
            "working" => 0,
            _ if value.active_dispatch_id.is_some() => 1,
            "idle" => 2,
            _ => 3,
        }
    }

    let mut best_index_for_key: std::collections::HashMap<(&str, &str), usize> =
        std::collections::HashMap::new();
    let mut keep: Vec<bool> = vec![true; resolved.len()];
    for (idx, value) in resolved.iter().enumerate() {
        let channel = value
            .channel_id
            .as_deref()
            .or(value.thread_channel_id.as_deref());
        if let (Some(cid), Some(aid)) = (channel, value.agent_id.as_deref()) {
            let key = (cid, aid);
            match best_index_for_key.get(&key) {
                None => {
                    best_index_for_key.insert(key, idx);
                }
                Some(&prev_idx) => {
                    let prev_priority = effective_priority(&resolved[prev_idx]);
                    let curr_priority = effective_priority(value);
                    if curr_priority < prev_priority {
                        keep[prev_idx] = false;
                        best_index_for_key.insert(key, idx);
                    } else {
                        keep[idx] = false;
                    }
                }
            }
        }
    }

    resolved
        .into_iter()
        .enumerate()
        .filter_map(|(idx, value)| if keep[idx] { Some(value) } else { None })
        .collect()
}

pub fn build_channel_deeplinks(
    channel_id: Option<&str>,
    guild_id: Option<&str>,
) -> (Option<String>, Option<String>) {
    let channel = crate::utils::discord::normalize_discord_snowflake(channel_id);
    let guild = crate::utils::discord::normalize_discord_snowflake(guild_id);
    match (channel, guild) {
        (Some(c), Some(g)) => (
            Some(format!("https://discord.com/channels/{g}/{c}")),
            Some(format!("discord://discord.com/channels/{g}/{c}")),
        ),
        _ => (None, None),
    }
}

pub async fn load_agent_timeline_pg(
    pool: &PgPool,
    agent_id: &str,
    limit: i64,
) -> Result<Vec<AgentTimelineEvent>, AgentQueryLookupError> {
    if !agent_exists_pg(pool, agent_id).await? {
        return Err(AgentQueryLookupError::AgentNotFound);
    }
    let rows = sqlx::query_as(
        "
            SELECT
                id::TEXT,
                'session' AS source,
                'session' AS type,
                COALESCE(session_key, 'session') AS title,
                status,
                (EXTRACT(EPOCH FROM created_at) * 1000)::BIGINT AS timestamp,
                CASE
                    WHEN last_heartbeat IS NOT NULL AND created_at IS NOT NULL
                    THEN ((EXTRACT(EPOCH FROM last_heartbeat) - EXTRACT(EPOCH FROM created_at)) * 1000)::BIGINT
                    ELSE NULL
                END AS duration_ms,
                NULL::TEXT AS dispatch_id,
                NULL::JSONB AS route_detail
            FROM sessions
            WHERE agent_id = $1
        UNION ALL
            SELECT 'route:' || a.id::TEXT, 'dispatch', 'routing', COALESCE(NULLIF(BTRIM(a.detail->>'target_instance_id'), ''), a.entity_id),
                   'selected', (EXTRACT(EPOCH FROM a.timestamp) * 1000)::BIGINT,
                   NULL::BIGINT, a.entity_id, a.detail
            FROM audit_logs a
            WHERE a.entity_type = $3 AND a.action = $4 AND a.actor = $5
              AND a.detail->>'agent_id' = $1
              AND NULLIF(BTRIM(a.detail->>'target_instance_id'), '') IS NOT NULL
              AND a.detail->'matched_rule_ids'->>0 IS NOT NULL
        ORDER BY timestamp DESC, id DESC
        LIMIT $2
    ",
    )
    .bind(agent_id)
    .bind(limit)
    .bind(routing_audit::ENTITY)
    .bind(routing_audit::ACTION)
    .bind(routing_audit::ACTOR)
    .fetch_all(pool)
    .await?;
    Ok(build_agent_timeline(rows))
}

fn build_agent_timeline(rows: Vec<AgentTimelineEvent>) -> Vec<AgentTimelineEvent> {
    rows.into_iter()
        .filter_map(|mut event| {
            if let Some(dispatch_id) = event.dispatch_id.take() {
                let route_detail = event.route_detail.take()?;
                event.decision_trace = Some(routing_audit::decision_trace(route_detail)?);
                event.detail = Some(AgentTimelineDetail { dispatch_id });
            }
            Some(event)
        })
        .collect()
}

pub async fn mark_session_disconnected_pg(pool: &PgPool, session_key: &str) {
    sqlx::query(
        "UPDATE sessions
         SET status = 'disconnected',
             active_dispatch_id = NULL,
             claude_session_id = NULL,
             raw_provider_session_id = NULL
         WHERE session_key = $1",
    )
    .bind(session_key)
    .execute(pool)
    .await
    .ok();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dispatched_session_service_maps_happy_row() {
        let sessions = build_agent_dispatched_sessions(
            vec![AgentDispatchedSessionRow {
                id: 7,
                session_key: Some("remote:agentdesk-1".to_string()),
                agent_id: Some("project-agentdesk".to_string()),
                provider: Some("codex".to_string()),
                raw_status: Some("awaiting_bg".to_string()),
                active_dispatch_id: Some("dispatch-1".to_string()),
                model: Some("gpt-5.3-codex".to_string()),
                tokens: 42,
                cwd: Some("/work/repo".to_string()),
                last_heartbeat: Some("2026-05-06T01:00:00+00:00".parse().unwrap()),
                thread_channel_id: Some("1501302620690000000".to_string()),
                kanban_card_id: Some("card-1".to_string()),
            }],
            Some("1900000000000847601"),
        );

        assert_eq!(sessions.len(), 1);
        let web = "https://discord.com/channels/1900000000000847601/1501302620690000000";
        let deep = "discord://discord.com/channels/1900000000000847601/1501302620690000000";
        assert_eq!(
            json!(&sessions[0]),
            json!({
                "id": 7,
                "session_key": "remote:agentdesk-1",
                "agent_id": "project-agentdesk",
                "provider": "codex",
                "status": "awaiting_bg",
                "active_dispatch_id": null,
                "model": "gpt-5.3-codex",
                "tokens": 42,
                "cwd": "/work/repo",
                "last_heartbeat": "2026-05-06T01:00:00+00:00",
                "thread_channel_id": "1501302620690000000",
                "channel_id": "1501302620690000000",
                "thread_id": "1501302620690000000",
                "guild_id": "1900000000000847601",
                "channel_web_url": web,
                "channel_deeplink_url": deep,
                "deeplink_url": web,
                "thread_deeplink_url": deep,
                "kanban_card_id": "card-1",
            })
        );
    }

    #[test]
    fn dispatched_session_service_maps_empty_rows() {
        let sessions = build_agent_dispatched_sessions(Vec::new(), Some("guild-1"));

        assert!(sessions.is_empty());
    }

    #[test]
    fn timeline_service_maps_happy_row() {
        let events = build_agent_timeline(vec![
            AgentTimelineEvent {
                id: "dispatch-1".to_string(),
                source: "dispatch".to_string(),
                event_type: "implementation".to_string(),
                title: Some("Implement service split".to_string()),
                status: Some("completed".to_string()),
                timestamp: Some(1_777_777_000),
                duration_ms: Some(4200),
                ..Default::default()
            },
            AgentTimelineEvent {
                id: "route:7".to_string(),
                source: "dispatch".to_string(),
                event_type: "routing".to_string(),
                title: Some("runner-1".to_string()),
                status: Some("selected".to_string()),
                timestamp: Some(1_777_776_000),
                dispatch_id: Some("intake:1".to_string()),
                route_detail: Some(json!({
                    "agent_id": "project-agentdesk",
                    "target_instance_id": "runner-1",
                    "matched_rule_ids": ["preferred_label_match"],
                    "eligible_candidates": 2,
                    "requirements_checked": false,
                })),
                ..Default::default()
            },
        ]);
        let events: Vec<_> = events.iter().map(|event| json!(event)).collect();

        assert_eq!(
            events,
            vec![
                json!({
                    "id": "dispatch-1",
                    "source": "dispatch",
                    "type": "implementation",
                    "title": "Implement service split",
                    "status": "completed",
                    "timestamp": 1_777_777_000,
                    "duration_ms": 4200,
                }),
                json!({
                    "id": "route:7",
                    "source": "dispatch",
                    "type": "routing",
                    "title": "runner-1",
                    "status": "selected",
                    "timestamp": 1_777_776_000,
                    "duration_ms": null,
                    "detail": {"dispatch_id": "intake:1"},
                    "decision_trace": {
                        "policy_name": "intake_routing",
                        "hit_policy": "first_match",
                        "matched_rule_ids": ["preferred_label_match"],
                        "inputs": {
                            "target_instance_id": "runner-1",
                            "eligible_candidates": 2,
                            "requirements_checked": false,
                        },
                    },
                })
            ]
        );
    }

    #[test]
    fn timeline_service_maps_empty_rows() {
        let events = build_agent_timeline(Vec::new());

        assert!(events.is_empty());
    }

    #[test]
    fn dedup_dispatched_sessions_collapses_same_agent_channel_across_providers() {
        let stale = DispatchedSessionView {
            agent_id: Some("project-agentdesk".into()),
            provider: Some("codex".into()),
            status: "idle".into(),
            thread_channel_id: Some("100000000000000073".into()),
            channel_id: Some("100000000000000073".into()),
            ..Default::default()
        };
        let fresh = DispatchedSessionView {
            agent_id: Some("project-agentdesk".into()),
            provider: Some("claude".into()),
            status: "working".into(),
            active_dispatch_id: Some("dispatch-1".into()),
            thread_channel_id: Some("100000000000000073".into()),
            channel_id: Some("100000000000000073".into()),
            ..Default::default()
        };

        let result = dedup_dispatched_sessions(vec![stale, fresh]);

        assert_eq!(result.len(), 1);
        assert_eq!(result[0].status, "working");
        assert_eq!(result[0].provider.as_deref(), Some("claude"));
    }

    #[test]
    fn build_channel_deeplinks_emits_https_and_discord_scheme_pair() {
        let (web, deep) =
            build_channel_deeplinks(Some("1482703373600000011"), Some("100000000000000071"));

        assert_eq!(
            web.as_deref(),
            Some("https://discord.com/channels/100000000000000071/1482703373600000011"),
        );
        assert_eq!(
            deep.as_deref(),
            Some("discord://discord.com/channels/100000000000000071/1482703373600000011"),
        );

        let (web_none, deep_none) = build_channel_deeplinks(Some("1482703373600000011"), None);
        assert!(web_none.is_none());
        assert!(deep_none.is_none());

        let (web_bad_guild, deep_bad_guild) =
            build_channel_deeplinks(Some("1482703373600000011"), Some("123"));
        assert!(web_bad_guild.is_none());
        assert!(deep_bad_guild.is_none());

        let (web_bad_channel, deep_bad_channel) =
            build_channel_deeplinks(Some("thread-work-completed"), Some("100000000000000071"));
        assert!(web_bad_channel.is_none());
        assert!(deep_bad_channel.is_none());
    }
}
