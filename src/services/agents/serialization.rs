//! Agent JSON serialization helpers (#3037 bucket 4).

use serde::Serialize;
use serde_json::{Value, json};

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct AgentSkillView {
    pub id: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub source_path: Option<String>,
    pub trigger_patterns: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct DispatchedSessionView {
    pub id: i64,
    pub session_key: Option<String>,
    pub agent_id: Option<String>,
    pub provider: Option<String>,
    pub status: String,
    pub active_dispatch_id: Option<String>,
    pub model: Option<String>,
    pub tokens: i64,
    pub cwd: Option<String>,
    pub last_heartbeat: Option<String>,
    pub thread_channel_id: Option<String>,
    pub channel_id: Option<String>,
    pub thread_id: Option<String>,
    pub guild_id: Option<String>,
    pub channel_web_url: Option<String>,
    pub channel_deeplink_url: Option<String>,
    pub deeplink_url: Option<String>,
    pub thread_deeplink_url: Option<String>,
    pub kanban_card_id: Option<String>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct AgentDispatchedSessionsResponse {
    pub sessions: Vec<DispatchedSessionView>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct AgentSkillsResponse {
    pub skills: Vec<AgentSkillView>,
    pub shared_skills: Vec<AgentSkillView>,
    pub total_count: usize,
}

#[derive(Debug, Serialize)]
pub struct TimelineEventView {
    pub id: String,
    pub source: String,
    #[serde(rename = "type")]
    pub event_type: String,
    pub title: Option<String>,
    pub status: Option<String>,
    pub timestamp: Option<i64>,
    pub duration_ms: Option<i64>,
}

pub fn agent_skill_view(
    id: String,
    name: Option<String>,
    description: Option<String>,
    source_path: Option<String>,
    trigger_patterns: Option<String>,
    updated_at: Option<String>,
) -> AgentSkillView {
    AgentSkillView {
        id,
        name,
        description,
        source_path,
        trigger_patterns,
        updated_at,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn dispatched_session_view(
    id: i64,
    session_key: Option<String>,
    agent_id: Option<String>,
    provider: Option<String>,
    status: &str,
    active_dispatch_id: Option<String>,
    model: Option<String>,
    tokens: i64,
    cwd: Option<String>,
    last_heartbeat: Option<String>,
    thread_channel_id: Option<String>,
    guild_id: Option<String>,
    channel_web_url: Option<String>,
    channel_deeplink_url: Option<String>,
    kanban_card_id: Option<String>,
) -> DispatchedSessionView {
    DispatchedSessionView {
        id,
        session_key,
        agent_id,
        provider,
        status: status.to_string(),
        active_dispatch_id,
        model,
        tokens,
        cwd,
        last_heartbeat,
        thread_channel_id: thread_channel_id.clone(),
        channel_id: thread_channel_id.clone(),
        thread_id: thread_channel_id,
        guild_id,
        channel_web_url: channel_web_url.clone(),
        channel_deeplink_url: channel_deeplink_url.clone(),
        deeplink_url: channel_web_url,
        thread_deeplink_url: channel_deeplink_url,
        kanban_card_id,
    }
}

pub fn timeline_event_json(
    id: String,
    source: String,
    event_type: String,
    title: Option<String>,
    status: Option<String>,
    timestamp: Option<i64>,
    duration_ms: Option<i64>,
) -> Value {
    json!(TimelineEventView {
        id,
        source,
        event_type,
        title,
        status,
        timestamp,
        duration_ms,
    })
}

/// Issue #1241: dedupe dispatched-session rows by `(channel_id, agent_id)`.
///
/// The previous key was `(channel_id, provider)`; that let two rows for the
/// same agent in the same Discord channel survive whenever a stale alt-provider
/// session lingered. Using `(channel_id, agent_id)` collapses each agent to one
/// canonical row per channel even when a legacy session row carries a different
/// provider snapshot.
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

    let mut best_index_for_key: std::collections::HashMap<(String, String), usize> =
        std::collections::HashMap::new();
    let mut keep: Vec<bool> = vec![true; resolved.len()];
    for (idx, value) in resolved.iter().enumerate() {
        let channel = value
            .channel_id
            .as_deref()
            .or(value.thread_channel_id.as_deref());
        let agent_id = value.agent_id.as_deref();
        if let (Some(cid), Some(aid)) = (channel, agent_id) {
            let key = (cid.to_string(), aid.to_string());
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

/// Build Discord web and deep-link URLs for a channel. Returns `(None, None)`
/// when either channel id or guild id is missing so callers can render a plain
/// text fallback.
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn agent_skills_response_preserves_empty_shared_list() {
        let skills = serde_json::to_value(AgentSkillsResponse {
            skills: vec![agent_skill_view(
                "skill-1".into(),
                None,
                None,
                None,
                None,
                None,
            )],
            shared_skills: Vec::new(),
            total_count: 1,
        })
        .unwrap();
        assert_eq!(
            skills,
            json!({
                "skills": [{"id": "skill-1", "name": null, "description": null, "source_path": null, "trigger_patterns": null, "updated_at": null}],
                "sharedSkills": [],
                "totalCount": 1,
            })
        );
    }

    #[test]
    fn dedup_dispatched_sessions_collapses_same_agent_channel_across_providers() {
        let session = |id, provider: &str, status, active_dispatch_id: Option<&str>| {
            dispatched_session_view(
                id,
                None,
                Some("project-agentdesk".to_string()),
                Some(provider.to_string()),
                status,
                active_dispatch_id.map(str::to_string),
                None,
                0,
                None,
                None,
                Some("100000000000000073".to_string()),
                None,
                None,
                None,
                None,
            )
        };
        let result = dedup_dispatched_sessions(vec![
            session(7, "codex", "idle", None),
            session(8, "claude", "working", Some("dispatch-1")),
        ]);

        assert_eq!(result.len(), 1);
        assert_eq!(result[0].status, "working");
        assert_eq!(result[0].provider.as_deref(), Some("claude"));
    }

    #[test]
    fn build_channel_deeplinks_emits_https_and_discord_scheme_pair() {
        let (web, deep) =
            build_channel_deeplinks(Some("1485506232256168011"), Some("100000000000000071"));

        assert_eq!(
            web.as_deref(),
            Some("https://discord.com/channels/100000000000000071/1485506232256168011"),
        );
        assert_eq!(
            deep.as_deref(),
            Some("discord://discord.com/channels/100000000000000071/1485506232256168011"),
        );

        let (web_none, deep_none) = build_channel_deeplinks(Some("1485506232256168011"), None);
        assert!(web_none.is_none());
        assert!(deep_none.is_none());

        let (web_bad_guild, deep_bad_guild) =
            build_channel_deeplinks(Some("1485506232256168011"), Some("123"));
        assert!(web_bad_guild.is_none());
        assert!(deep_bad_guild.is_none());

        let (web_bad_channel, deep_bad_channel) =
            build_channel_deeplinks(Some("thread-work-completed"), Some("100000000000000071"));
        assert!(web_bad_channel.is_none());
        assert!(deep_bad_channel.is_none());
    }

    #[test]
    fn agent_leaf_response_shapes_are_stable() {
        assert_eq!(
            timeline_event_json(
                "dispatch-1".to_string(),
                "dispatch".to_string(),
                "implementation".to_string(),
                Some("Build".to_string()),
                Some("completed".to_string()),
                Some(1777777000),
                Some(4200),
            ),
            json!({
                "id": "dispatch-1",
                "source": "dispatch",
                "type": "implementation",
                "title": "Build",
                "status": "completed",
                "timestamp": 1777777000,
                "duration_ms": 4200,
            })
        );
    }

    #[test]
    fn dispatched_session_response_shape_keeps_dashboard_aliases() {
        let session = dispatched_session_view(
            7,
            Some("host:session".to_string()),
            Some("agent-1".to_string()),
            Some("codex".to_string()),
            "working",
            Some("dispatch-1".to_string()),
            Some("gpt-5.3-codex".to_string()),
            123,
            Some("/work/repo".to_string()),
            Some("2026-05-06T01:00:00+00:00".to_string()),
            Some("channel-1".to_string()),
            Some("guild-1".to_string()),
            Some("https://discord.com/channels/guild-1/channel-1".to_string()),
            Some("discord://discord.com/channels/guild-1/channel-1".to_string()),
            Some("card-1".to_string()),
        );

        assert_eq!(
            serde_json::to_value(session).unwrap(),
            json!({
                "id": 7,
                "session_key": "host:session",
                "agent_id": "agent-1",
                "provider": "codex",
                "status": "working",
                "active_dispatch_id": "dispatch-1",
                "model": "gpt-5.3-codex",
                "tokens": 123,
                "cwd": "/work/repo",
                "last_heartbeat": "2026-05-06T01:00:00+00:00",
                "thread_channel_id": "channel-1",
                "channel_id": "channel-1",
                "thread_id": "channel-1",
                "guild_id": "guild-1",
                "channel_web_url": "https://discord.com/channels/guild-1/channel-1",
                "channel_deeplink_url": "discord://discord.com/channels/guild-1/channel-1",
                "deeplink_url": "https://discord.com/channels/guild-1/channel-1",
                "thread_deeplink_url": "discord://discord.com/channels/guild-1/channel-1",
                "kanban_card_id": "card-1",
            })
        );
    }
}
