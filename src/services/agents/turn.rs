use super::query::{AgentQueryLookupError, pg_timestamp_to_rfc3339};
use serde::Serialize;
use serde_json::Value;
use sqlx::Row;
use sqlx::postgres::PgRow;
use std::collections::HashMap;
use std::time::Instant;

use crate::db::agents::{AgentChannelBindings, load_agent_channel_bindings_pg};
#[cfg(unix)]
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedObservation, HostedState,
};
use crate::db::dispatched_sessions::hosted_execution::{HostedLookup, HostedRecord};
use crate::db::session_status::{IDLE, TURN_ACTIVE};
use crate::services::session_activity::SessionActivityResolver;

#[derive(Debug, Clone)]
pub struct AgentTurnSession {
    pub runtime_channel_id: Option<String>,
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
    runtime_channel_id: Option<String>,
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
            runtime_channel_id: row.try_get("runtime_channel_id")?,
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
        effective.apply_current_presence(busy);
        AgentTurnSession {
            runtime_channel_id: self.runtime_channel_id,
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
    find_agent_turn_session_matching_pg(pool, agent_id, |_| true).await
}

pub async fn find_agent_turn_session_matching_pg(
    pool: &sqlx::PgPool,
    agent_id: &str,
    matches_channel: impl Fn(Option<&str>) -> bool,
) -> Result<Option<AgentTurnSession>, sqlx::Error> {
    let rows = load_agent_turn_rows_pg(pool, agent_id)
        .await?
        .iter()
        .map(|row| AgentTurnSessionRow::from_pg(row, agent_id))
        .collect::<Result<Vec<_>, _>>()?;
    let mut other_active = None;
    let mut idle = None;
    for session in resolve_agent_turn_sessions(rows) {
        if session.is_working {
            if matches_channel(session.runtime_channel_id.as_deref()) {
                return Ok(Some(session));
            }
            other_active.get_or_insert(session);
        } else if idle.is_none() && matches_channel(session.runtime_channel_id.as_deref()) {
            idle = Some(session);
        }
    }
    Ok(other_active.or(idle))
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
                s.last_heartbeat,
                s.created_at,
                COALESCE(NULLIF(s.thread_channel_id::text,''),s.channel_id::text) AS runtime_channel_id,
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
    turn_presence: fn(&AgentChannelBindings, &str) -> (Option<u64>, Value),
) -> Result<(AgentTurnStatus, Value), AgentQueryLookupError> {
    let started = Instant::now();
    let bindings = load_agent_channel_bindings_pg(pool, agent_id)
        .await?
        .ok_or(AgentQueryLookupError::AgentNotFound)?;
    let raw = load_agent_turn_rows_pg(pool, agent_id).await?;
    let (primary, presence) = turn_presence(&bindings, agent_id);
    let primary_busy = match presence["activity"].as_str() {
        Some("busy") => Some(true),
        Some("idle") => Some(false),
        _ => None,
    };
    let mut channel_activity = HashMap::from([(primary, primary_busy)]);
    let mut resolver = SessionActivityResolver::new();
    let sessions = raw
        .iter()
        .map(|raw| {
            let row = AgentTurnSessionRow::from_pg(raw, agent_id)?;
            let channel = [row.thread_channel_id.as_deref(), raw.try_get("channel_id")?]
                .into_iter()
                .flatten()
                .map(|id| id.trim())
                .find(|id| !id.is_empty());
            let id = match channel {
                Some(id) => id.parse::<u64>().ok(),
                None => primary,
            };
            let busy = channel_activity
                .entry(id)
                .or_insert_with(|| turn_busy(channel));
            let session = row.resolve(&mut resolver, *busy);
            if session.effective_status == TURN_ACTIVE {
                *busy = None;
            }
            Ok(session)
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
    let status = build_agent_turn_status(agent_id, &sessions, primary_busy == Some(true));
    tracing::debug!(
        agent_id,
        session_rows = raw.len(),
        total_ms = started.elapsed().as_millis() as u64,
        "agent turn status lookup"
    );
    Ok((status, presence))
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct AgentTurnStatus {
    #[serde(skip)]
    #[cfg_attr(feature = "dashboard-ts", ts(skip))]
    channel: Option<String>,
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
    tool_count: Option<usize>,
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

fn build_agent_turn_status(
    agent_id: &str,
    sessions: &[AgentTurnSession],
    primary_busy: bool,
) -> AgentTurnStatus {
    let active = sessions.iter().find(|s| s.effective_status == TURN_ACTIVE);
    let (status, session) = if primary_busy || active.is_some() {
        (TURN_ACTIVE, active.cloned())
    } else {
        let session = select_agent_turn_session(sessions);
        let status = session
            .as_ref()
            .filter(|s| s.is_working)
            .map_or(IDLE, |s| s.effective_status);
        (status, session)
    };
    let mut payload = AgentTurnStatus {
        channel: None,
        agent_id: agent_id.to_string(),
        status,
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
        tool_count: None,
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
    if session.is_working && status == TURN_ACTIVE {
        payload.channel = session.runtime_channel_id;
    }
    payload.tmux_session = extract_tmux_name(&session.session_key);
    payload.session_key = Some(session.session_key);
    payload.provider = session.provider;
    payload.thread_channel_id = session.thread_channel_id;
    payload.last_heartbeat = session.last_heartbeat;
    payload.host_unsupported = session.host_unsupported;
    payload
}

impl AgentTurnStatus {
    pub fn live_channel(&self) -> Option<&str> {
        self.channel.as_deref()
    }

    pub fn show_live_tools(&mut self, turns: &[Value]) {
        let Some(channel) = self.live_channel() else {
            return;
        };
        let eligible = |turn: &&Value| {
            turn["status"] == "running"
                && turn["agent_id"].as_str() == Some(self.agent_id.as_str())
                && turn["channel_id"].as_str() == Some(channel)
                && turn["provider"].as_str() == self.provider.as_deref()
        };
        let mut possible = turns.iter().filter(eligible);
        let mut exact = possible.clone().filter(|turn| {
            self.session_key.is_some()
                && turn["session_key"].as_str() == self.session_key.as_deref()
        });
        let chosen = match exact.next() {
            Some(turn) if exact.next().is_none() => turn,
            None => match possible.next() {
                Some(turn) if turn["session_key"].is_null() && possible.next().is_none() => turn,
                _ => return,
            },
            _ => return,
        };
        let Some(stamp) = chosen["created_at"].as_str() else {
            return;
        };
        let start = chrono::DateTime::parse_from_rfc3339(stamp)
            .map(|t| t.to_utc())
            .or_else(|_| {
                chrono::NaiveDateTime::parse_from_str(stamp, "%Y-%m-%d %H:%M:%S")
                    .map(|t| t.and_utc())
            });
        let Ok(start) = start else {
            return;
        };
        let mut tools: Vec<(Option<&str>, Option<i64>, TurnToolEvent)> = Vec::new();
        for event in chosen["events"].as_array().into_iter().flatten() {
            let span = event["span_id"]
                .as_str()
                .or_else(|| event["execution_id"].as_str());
            let name = event["tool_name"].as_str();
            match event["kind"].as_str() {
                Some("tool_use") => {
                    let summary = event["summary"]
                        .as_str()
                        .filter(|v| !v.is_empty())
                        .or(name)
                        .unwrap_or("")
                        .to_owned();
                    tools.push((
                        span,
                        event["offset_ms"].as_i64(),
                        TurnToolEvent {
                            kind: "tool",
                            status: match event["status"].as_str() {
                                Some("success" | "completed") => "success",
                                Some("error" | "failed") => "error",
                                Some("stopped" | "cancelled") => "cancelled",
                                _ => "running",
                            },
                            tool_name: name.map(str::to_owned),
                            line: summary.clone(),
                            summary,
                        },
                    ));
                }
                Some("tool_result") => {
                    let mut matches = tools.iter_mut().filter(|(key, _, e)| {
                        e.status == "running"
                            && if span.is_some() {
                                *key == span
                            } else {
                                name.is_none() || e.tool_name.as_deref() == name
                            }
                    });
                    if let Some((_, _, e)) = matches.next()
                        && matches.next().is_none()
                    {
                        e.status = if event["is_error"] == true || event["status"] == "error" {
                            "error"
                        } else {
                            "success"
                        };
                    }
                }
                Some("result" | "error") if event["parent_span_id"].is_null() => return,
                _ => {}
            }
        }
        self.started_at = Some(start.to_rfc3339());
        if let Some((_, offset, e)) = tools.iter().rev().find(|(_, _, e)| e.status == "running") {
            self.current_tool_line = e.tool_name.clone().or_else(|| Some(e.line.clone()));
            self.updated_at = offset
                .and_then(|ms| u64::try_from(ms).ok())
                .and_then(|ms| {
                    chrono::TimeDelta::from_std(std::time::Duration::from_millis(ms)).ok()
                })
                .and_then(|d| start.checked_add_signed(d))
                .map(|d| d.to_rfc3339());
        }
        self.tool_count = Some(tools.len());
        self.tool_events = tools.into_iter().map(|(_, _, event)| event).collect();
    }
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
            runtime_channel_id: None,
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
