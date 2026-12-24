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
    pub effective_active_dispatch_id: Option<String>,
    pub is_working: bool,
    pub turn_nonce: Option<String>,
    /// Why the session may not be probed or captured by its tmux name, if it may not.
    pub host_unsupported: Option<String>,
    #[cfg(unix)]
    pub herdr_stop: Option<AgentHerdrStop>,
}

#[cfg(unix)]
#[derive(Debug, Clone)]
pub struct AgentHerdrStop {
    session_id: i64,
    agent_id: String,
    pub execution: Box<HostedExecution>,
    pub turn_nonce: Option<String>,
}

#[cfg(unix)]
impl AgentHerdrStop {
    fn from_row(row: &PgRow, agent_id: &str) -> Result<Option<Self>, sqlx::Error> {
        let raw: Option<serde_json::Value> = row.try_get("hosted_execution")?;
        let HostedRecord::Known(execution) = HostedRecord::decode(raw.as_ref()) else {
            return Ok(None);
        };
        if execution.state != HostedState::Bound {
            return Ok(None);
        }
        Ok(Some(Self {
            session_id: row.try_get("id")?,
            agent_id: agent_id.to_owned(),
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
        .bind(sqlx::types::Json(self.execution.as_ref()))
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
    active_dispatch_id: Option<String>,
    last_heartbeat: Option<String>,
    created_at: Option<String>,
    thread_channel_id: Option<String>,
    host_unsupported: Option<String>,
    #[cfg(unix)]
    herdr_stop: Option<AgentHerdrStop>,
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
            active_dispatch_id: row.try_get("active_dispatch_id")?,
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
            herdr_stop: AgentHerdrStop::from_row(row, agent_id)?,
        })
    }

    fn resolve(
        self,
        resolver: &mut SessionActivityResolver,
        busy: Option<bool>,
    ) -> AgentTurnSession {
        let session_key =
            (!self.session_key.trim().is_empty()).then_some(self.session_key.as_str());
        let mut effective = resolver.resolve_db_only(
            session_key,
            self.raw_status.as_deref(),
            self.active_dispatch_id.as_deref(),
            self.last_heartbeat.as_deref(),
        );
        effective.apply_presence(self.raw_status.as_deref(), busy);
        AgentTurnSession {
            session_key: self.session_key,
            provider: self.provider,
            last_heartbeat: self.last_heartbeat,
            created_at: self.created_at,
            thread_channel_id: self.thread_channel_id,
            effective_status: effective.status,
            effective_active_dispatch_id: effective.active_dispatch_id,
            is_working: effective.is_working,
            host_unsupported: self.host_unsupported,
            turn_nonce: self.turn_nonce,
            #[cfg(unix)]
            herdr_stop: self.herdr_stop,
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

/// Every row's effective session state, in the rows' recency order.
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
                s.provider, s.identity_kind, s.discord_token_hash, s.channel_id,
                s.status,
                s.active_dispatch_id,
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
    let status = build_agent_turn_status(agent_id, session, &sessions);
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
    agent_id: String,
    status: &'static str,
    started_at: Option<String>,
    updated_at: Option<String>,
    recent_output: Option<String>,
    recent_output_source: &'static str,
    session_key: Option<String>,
    tmux_session: Option<String>,
    provider: Option<String>,
    thread_channel_id: Option<String>,
    active_dispatch_id: Option<String>,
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
    active_dispatch_id: Option<String>,
    session_created_at: Option<String>,
    last_heartbeat: Option<String>,
}

fn build_agent_turn_status(
    agent_id: &str,
    session: Option<AgentTurnSession>,
    sessions: &[AgentTurnSession],
) -> AgentTurnStatus {
    let mut payload = AgentTurnStatus {
        agent_id: agent_id.to_string(),
        status: "idle",
        started_at: None,
        updated_at: None,
        recent_output: None,
        recent_output_source: "none",
        session_key: None,
        tmux_session: None,
        provider: None,
        thread_channel_id: None,
        active_dispatch_id: None,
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
                active_dispatch_id: session.effective_active_dispatch_id.clone(),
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
    payload.active_dispatch_id = session.effective_active_dispatch_id;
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
            active_dispatch_id: None,
            last_heartbeat: Some("2026-05-06T03:45:52Z".to_string()),
            created_at: Some("2026-05-06T03:40:00Z".to_string()),
            thread_channel_id: Some("thread-1".to_string()),
            host_unsupported: None,
            #[cfg(unix)]
            herdr_stop: None,
        }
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
