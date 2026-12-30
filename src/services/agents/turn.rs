use super::query::{AgentQueryLookupError, pg_timestamp_to_rfc3339};
use serde::Serialize;
use sqlx::Row;
use sqlx::postgres::PgRow;
use std::time::Instant;

use crate::db::agents::{AgentChannelBindings, load_agent_channel_bindings_pg};
#[cfg(unix)]
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedObservation, HostedState,
};
use crate::db::dispatched_sessions::hosted_execution::{HostedLookup, HostedRecord};
use crate::services::session_activity::SessionActivityResolver;

#[derive(Debug, Clone)]
pub struct AgentTurnSession {
    pub session_key: String,
    pub provider: Option<String>,
    pub last_heartbeat: Option<String>,
    pub created_at: Option<String>,
    pub thread_channel_id: Option<String>,
    pub effective_status: &'static str,
    pub is_working: bool,
    pub turn_nonce: Option<String>,
    pub host_unsupported: Option<String>,
    #[cfg(unix)]
    pub hosted_stop: Option<AgentHostedStop>,
}

#[cfg(unix)]
#[derive(Debug, Clone)]
pub struct AgentHostedStop {
    session_id: i64,
    agent_id: String,
    hosted: Option<serde_json::Value>,
    pub execution: Box<HostedExecution>,
    pub turn_nonce: Option<String>,
}

#[cfg(unix)]
impl AgentHostedStop {
    fn from_row(row: &PgRow, agent_id: &str) -> Result<Option<Self>, sqlx::Error> {
        let hosted: Option<serde_json::Value> = row.try_get("hosted_execution")?;
        let HostedRecord::Known(execution) = HostedRecord::decode(hosted.as_ref()) else {
            return Ok(None);
        };
        if execution.state != HostedState::Bound {
            return Ok(None);
        }
        Ok(Some(Self {
            session_id: row.try_get("id")?,
            agent_id: agent_id.to_owned(),
            hosted,
            execution,
            turn_nonce: row.try_get("active_turn_nonce")?,
        }))
    }

    pub fn matches(&self, row: &HostedObservation) -> bool {
        row.session_id() == self.session_id
            && matches!(&row.record, HostedRecord::Known(record) if *record == self.execution)
    }

    pub async fn still_assigned(&self, pool: &sqlx::PgPool) -> bool {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sessions
                WHERE id = $1 AND agent_id = $2 AND active_turn_nonce = $3 AND hosted_execution = $4)",
        )
        .bind(self.session_id)
        .bind(&self.agent_id)
        .bind(&self.turn_nonce)
        .bind(&self.hosted)
        .fetch_one(pool)
        .await
        .unwrap_or(false)
    }
}

#[derive(Debug, Clone, Default)]
struct AgentTurnSessionRow {
    session_key: String,
    provider: Option<String>,
    raw_status: Option<String>,
    turn_nonce: Option<String>,
    last_heartbeat: Option<String>,
    created_at: Option<String>,
    thread_channel_id: Option<String>,
    host_unsupported: Option<String>,
    #[cfg(unix)]
    hosted_stop: Option<AgentHostedStop>,
}

impl AgentTurnSessionRow {
    fn from_pg(row: &PgRow, agent_id: &str) -> Result<Self, sqlx::Error> {
        #[cfg(not(unix))]
        let _ = agent_id;
        Ok(Self {
            session_key: row.try_get("session_key")?,
            provider: row.try_get("provider")?,
            raw_status: row.try_get("status")?,
            turn_nonce: row.try_get("active_turn_nonce")?,
            last_heartbeat: pg_timestamp_to_rfc3339(row.try_get("last_heartbeat")?),
            created_at: pg_timestamp_to_rfc3339(row.try_get("created_at")?),
            thread_channel_id: row.try_get("thread_channel_id")?,
            host_unsupported: match HostedLookup::from_session_row(row) {
                HostedLookup::Found(found) => matches!(found.record, HostedRecord::Unknown(_)),
                HostedLookup::Missing => false,
                HostedLookup::Unknown(_) | HostedLookup::Conflict(_) => true,
            }
            .then(|| "execution identity unverified".into()),
            #[cfg(unix)]
            hosted_stop: AgentHostedStop::from_row(row, agent_id)?,
        })
    }

    fn resolve(
        self,
        resolver: &mut SessionActivityResolver,
        busy: Option<bool>,
    ) -> AgentTurnSession {
        let mut effective =
            resolver.resolve(self.raw_status.as_deref(), self.last_heartbeat.as_deref());
        effective.apply_presence(self.raw_status.as_deref(), busy);
        AgentTurnSession {
            session_key: self.session_key,
            provider: self.provider,
            last_heartbeat: self.last_heartbeat,
            created_at: self.created_at,
            thread_channel_id: self.thread_channel_id,
            effective_status: effective.status,
            is_working: effective.is_working,
            host_unsupported: self.host_unsupported,
            turn_nonce: self.turn_nonce,
            #[cfg(unix)]
            hosted_stop: self.hosted_stop,
        }
    }
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct TurnToolEvent {
    pub kind: &'static str,
    pub status: &'static str,
    pub tool_name: Option<String>,
    pub summary: String,
    pub line: String,
}

fn select_agent_turn_session(sessions: &[AgentTurnSession]) -> Option<AgentTurnSession> {
    sessions
        .iter()
        .find(|session| session.is_working)
        .or_else(|| sessions.first())
        .cloned()
}

fn resolve_agent_turn_sessions(rows: Vec<AgentTurnSessionRow>) -> Vec<AgentTurnSession> {
    let mut resolver = SessionActivityResolver::new();
    rows.into_iter()
        .map(|row| row.resolve(&mut resolver, None))
        .collect()
}

pub async fn find_agent_turn_session_pg(
    pool: &sqlx::PgPool,
    agent_id: &str,
) -> Result<Option<AgentTurnSession>, sqlx::Error> {
    let rows = load_agent_turn_rows_pg(pool, agent_id)
        .await?
        .iter()
        .map(|row| AgentTurnSessionRow::from_pg(row, agent_id))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(select_agent_turn_session(&resolve_agent_turn_sessions(
        rows,
    )))
}

async fn load_agent_turn_rows_pg(
    pool: &sqlx::PgPool,
    agent_id: &str,
) -> Result<Vec<PgRow>, sqlx::Error> {
    sqlx::query(
        "SELECT COALESCE(s.session_key, '') AS session_key,
                s.id, s.active_turn_nonce, s.hosted_execution, s.claude_session_id, s.raw_provider_session_id,
                s.provider, s.identity_kind, s.discord_token_hash, s.channel_id, s.instance_id,
                s.status,
                s.last_heartbeat,
                s.created_at,
                s.thread_channel_id::TEXT AS thread_channel_id
         FROM sessions s
         WHERE s.agent_id = $1
         ORDER BY s.last_heartbeat DESC NULLS LAST, s.created_at DESC NULLS LAST, s.id DESC",
    )
    .bind(agent_id)
    .fetch_all(pool)
    .await
}

pub async fn load_agent_turn_status_pg(
    pool: &sqlx::PgPool,
    agent_id: &str,
    turn_busy: fn(Option<&str>) -> Option<bool>,
) -> Result<(AgentTurnStatus, AgentChannelBindings), AgentQueryLookupError> {
    let started = Instant::now();
    let bindings = load_agent_channel_bindings_pg(pool, agent_id)
        .await?
        .ok_or(AgentQueryLookupError::AgentNotFound)?;
    let raw = load_agent_turn_rows_pg(pool, agent_id).await?;
    let mut resolver = SessionActivityResolver::new();
    let sessions = raw
        .iter()
        .map(|raw| {
            let row = AgentTurnSessionRow::from_pg(raw, agent_id)?;
            let busy = turn_busy(
                row.thread_channel_id
                    .as_deref()
                    .or(raw.try_get("channel_id").ok()),
            );
            Ok(row.resolve(&mut resolver, busy))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
    let session = select_agent_turn_session(&sessions);
    let mut status = build_agent_turn_status(agent_id, session, &sessions);
    if let Some((session, row)) = sessions
        .iter()
        .zip(&raw)
        .find(|(session, _)| session.is_working)
    {
        let channel = session
            .thread_channel_id
            .clone()
            .filter(|s| !s.is_empty())
            .or(row.try_get("channel_id")?);
        if let (Some(channel), Some(provider)) = (channel, &session.provider) {
            status.live_target = Some(LiveTarget {
                channel,
                provider: provider.clone(),
                owner: row.try_get("instance_id")?,
            });
        }
    }
    tracing::debug!(
        agent_id,
        session_rows = raw.len(),
        total_ms = started.elapsed().as_millis() as u64,
        "agent turn status lookup"
    );
    Ok((status, bindings))
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct AgentTurnStatus {
    #[serde(skip)]
    #[cfg_attr(feature = "dashboard-ts", ts(skip))]
    pub live_target: Option<LiveTarget>,
    agent_id: String,
    status: &'static str,
    started_at: Option<String>,
    updated_at: Option<String>,
    session_key: Option<String>,
    tmux_session: Option<String>,
    provider: Option<String>,
    thread_channel_id: Option<String>,
    last_heartbeat: Option<String>,
    current_tool_line: Option<String>,
    prev_tool_status: Option<String>,
    tool_events: Vec<TurnToolEvent>,
    tool_count: usize,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    host_unsupported: Option<String>,
    active_sessions: Vec<ActiveAgentSession>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
struct ActiveAgentSession {
    session_key: String,
    tmux_session: Option<String>,
    provider: Option<String>,
    status: &'static str,
    thread_channel_id: Option<String>,
    session_created_at: Option<String>,
    last_heartbeat: Option<String>,
}

#[derive(Debug)]
pub struct LiveTarget {
    pub channel: String,
    pub provider: String,
    pub owner: Option<String>,
}

impl AgentTurnStatus {
    pub fn apply_live_turns(&mut self, turns: &[serde_json::Value]) {
        let (Some(target), Some(key)) = (&self.live_target, &self.session_key) else {
            return;
        };
        let Some(turn) = turns
            .iter()
            .filter(|turn| {
                turn["status"] == "running"
                    && turn["agent_id"] == self.agent_id
                    && turn["session_key"] == *key
                    && turn["channel_id"] == target.channel
                    && turn["provider"] == target.provider
            })
            .max_by_key(|turn| turn["created_at"].as_str())
        else {
            return;
        };
        let Some(events) = turn["events"].as_array() else {
            return;
        };
        let start = turn["created_at"].as_str().and_then(|value| {
            chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S")
                .ok()
                .map(|v| v.and_utc())
                .or_else(|| value.parse::<chrono::DateTime<chrono::Utc>>().ok())
        });
        if let Some(start) = start {
            self.started_at = Some(start.to_rfc3339());
            let elapsed = events
                .iter()
                .filter_map(|event| {
                    let offset = event["offset_ms"].as_i64()?;
                    offset.checked_add(event["exec_ms"].as_i64().unwrap_or_default())
                })
                .max();
            if let Some(updated) = elapsed
                .filter(|ms| *ms >= 0)
                .and_then(chrono::TimeDelta::try_milliseconds)
                .and_then(|dt| start.checked_add_signed(dt))
            {
                self.updated_at = Some(updated.to_rfc3339());
            }
        }
        self.tool_events = events
            .iter()
            .filter_map(|event| {
                if !event["parent_span_id"].is_null()
                    || !matches!(event["kind"].as_str(), Some("tool_use" | "task"))
                {
                    return None;
                }
                let name = crate::domain::tool_summary::class(event["tool_name"].as_str()?);
                let status = match event["status"].as_str() {
                    _ if event["is_error"] == true => "error",
                    Some("failed" | "error" | "cancelled" | "interrupted") => "error",
                    Some("running" | "in_progress" | "pending") => "running",
                    _ => "success",
                };
                Some(TurnToolEvent {
                    kind: "tool",
                    status,
                    tool_name: Some(name.clone()),
                    summary: name.clone(),
                    line: name,
                })
            })
            .collect();
        self.tool_count = self.tool_events.len();
        self.current_tool_line = self
            .tool_events
            .iter()
            .rev()
            .find(|e| e.status == "running")
            .map(|e| e.line.clone());
        self.prev_tool_status = self
            .tool_events
            .iter()
            .rev()
            .find(|e| e.status != "running")
            .map(|e| e.status.to_owned());
    }
}

fn build_agent_turn_status(
    agent_id: &str,
    session: Option<AgentTurnSession>,
    sessions: &[AgentTurnSession],
) -> AgentTurnStatus {
    let mut payload = AgentTurnStatus {
        live_target: None,
        agent_id: agent_id.to_string(),
        status: "idle",
        started_at: None,
        updated_at: None,
        session_key: None,
        tmux_session: None,
        provider: None,
        thread_channel_id: None,
        last_heartbeat: None,
        current_tool_line: None,
        prev_tool_status: None,
        tool_events: Vec::new(),
        tool_count: 0,
        host_unsupported: None,
        active_sessions: sessions
            .iter()
            .filter(|session| session.is_working)
            .map(|session| ActiveAgentSession {
                session_key: session.session_key.clone(),
                tmux_session: extract_tmux_name(&session.session_key),
                provider: session.provider.clone(),
                status: session.effective_status,
                thread_channel_id: session.thread_channel_id.clone(),
                session_created_at: session.created_at.clone(),
                last_heartbeat: session.last_heartbeat.clone(),
            })
            .collect(),
    };
    let Some(session) = session else {
        return payload;
    };
    payload.tmux_session = extract_tmux_name(&session.session_key);
    payload.session_key = Some(session.session_key);
    payload.provider = session.provider;
    payload.thread_channel_id = session.thread_channel_id;
    payload.last_heartbeat = session.last_heartbeat;
    payload.host_unsupported = session.host_unsupported;
    if !session.is_working {
        return payload;
    }

    payload.status = session.effective_status;
    payload.updated_at.clone_from(&payload.last_heartbeat);
    payload.started_at = session.created_at;
    payload
}

pub fn extract_tmux_name(session_key: &str) -> Option<String> {
    crate::domain::session_identity::tmux_name_from_session_key(session_key)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve_agent_turn_session_rows(rows: Vec<AgentTurnSessionRow>) -> Option<AgentTurnSession> {
        select_agent_turn_session(&resolve_agent_turn_sessions(rows))
    }

    fn session_row(session_key: &str, raw_status: &str) -> AgentTurnSessionRow {
        AgentTurnSessionRow {
            session_key: session_key.to_string(),
            provider: Some("codex".to_string()),
            raw_status: Some(raw_status.to_string()),
            turn_nonce: None,
            last_heartbeat: Some("2026-05-06T03:45:52Z".to_string()),
            created_at: Some("2026-05-06T03:40:00Z".to_string()),
            thread_channel_id: Some("thread-1".to_string()),
            host_unsupported: None,
            #[cfg(unix)]
            hosted_stop: None,
        }
    }

    #[test]
    fn active_turn_reports_only_public_tools_from_the_selected_live_session() {
        use serde_json::json;
        let mut row = session_row("remote:work", "turn_active");
        row.last_heartbeat = Some(chrono::Utc::now().to_rfc3339());
        let session = row.resolve(&mut SessionActivityResolver::new(), Some(true));
        let mut status = build_agent_turn_status("a", Some(session), &[]);
        status.live_target = Some(LiveTarget {
            channel: "thread-1".into(),
            provider: "codex".into(),
            owner: None,
        });
        let live = json!({"agent_id":"a","channel_id":"thread-1","provider":"codex","status":"running",
        "session_key":"remote:work","created_at":"2026-05-06 03:46:00",
        "events":[
          {"kind":"tool_use","tool_name":"Read","status":"completed","offset_ms":10,"exec_ms":100},
          {"kind":"tool_use","tool_name":"exec_command","status":"running","summary":"private-command","offset_ms":1000},
          {"kind":"tool_use","tool_name":"Write","parent_span_id":"agent","status":"running"}
        ]});
        let mut other = live.clone();
        other["session_key"] = json!("other");
        other["created_at"] = json!("2026-05-06 03:47:00");
        other["events"] = json!([]);
        status.apply_live_turns(&[live, other]);
        let body = serde_json::to_value(status).unwrap();
        assert_ne!(body["status"], "idle");
        assert_eq!(body["tool_count"], 2);
        assert_eq!(body["current_tool_line"], "Bash");
        assert_eq!(body["prev_tool_status"], "success");
        assert_eq!(body["tool_events"][0]["tool_name"], "Read");
        assert_eq!(body["updated_at"], "2026-05-06T03:46:01+00:00");
        assert!(!body.to_string().contains("private-command"));
    }

    #[test]
    fn turn_lookup_prefers_working_session_over_latest_idle() {
        let selected = resolve_agent_turn_session_rows(vec![
            session_row("remote:new-idle", "idle"),
            session_row("remote:background", "awaiting_bg"),
        ])
        .expect("selected turn session");

        assert_eq!(selected.session_key, "remote:background");
        assert_eq!(selected.effective_status, "awaiting_bg");
        assert!(selected.is_working);
    }

    #[test]
    fn turn_lookup_falls_back_to_latest_session_when_none_working() {
        let selected = resolve_agent_turn_session_rows(vec![
            session_row("remote:latest-idle", "idle"),
            session_row("remote:older-disconnected", "disconnected"),
        ])
        .expect("selected turn session");

        assert_eq!(selected.session_key, "remote:latest-idle");
        assert_eq!(selected.effective_status, "idle");
        assert_eq!(selected.thread_channel_id.as_deref(), Some("thread-1"));
        assert!(!selected.is_working);
    }
}
