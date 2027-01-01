use crate::domain::ids::ChannelId;
use adk_chat::services::chat::session_runtime::known_thread_parent;
use adk_runtime::services::transcript_view::{
    LiveTranscriptView, TranscriptChannelSummary, TranscriptCursor, TranscriptEventsMode,
    TranscriptListOptions, TranscriptSearch, fill_live_origins, get_transcript_pg,
    list_transcript_channels_pg, list_transcripts_page_pg, search_transcripts_pg,
    transcript_search_deadline,
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use chrono_tz::Asia::Seoul;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeSet, time::Duration};

use super::super::{etag, respond::require_db_pool};
use crate::app_state::AppState;
use crate::domain::provider::ProviderKind;
use crate::error::{AppError, AppResult};
use crate::services::agents::{query::agent_exists_pg, serialization::AgentTranscriptsResponse};
use crate::services::session_forwarding::{
    self, ForwardCallerContext, ForwardResolution, encode_path_segment, forward_json_response,
    is_forwarded_request, trusted_request,
};

#[derive(Debug, Deserialize)]
pub struct TranscriptQuery {
    limit: Option<usize>,
    before: Option<String>,
    channel_id: Option<String>,
    pub q: Option<String>,
    events: Option<String>,
}

async fn agent_pool<'a, R>(state: &'a AppState<R>, id: &str) -> AppResult<&'a sqlx::PgPool> {
    let pool = require_db_pool(state.pg_pool_ref())?;
    match agent_exists_pg(pool, id).await {
        Ok(true) => Ok(pool),
        Ok(false) => {
            Err(AppError::not_found("agent not found").with_context("reason", "agent_not_found"))
        }
        Err(e) => Err(AppError::database(format!("query: {e}"))),
    }
}

fn cursor(encoded: Option<&str>) -> AppResult<Option<TranscriptCursor>> {
    encoded
        .map(|value| {
            TranscriptCursor::decode(value).ok_or_else(|| {
                AppError::bad_request("invalid cursor").with_context("reason", "invalid_cursor")
            })
        })
        .transpose()
}

fn revalidated_json(headers: &HeaderMap, value: &impl Serialize) -> AppResult<Response> {
    let body = serde_json::to_string(value)
        .map_err(|e| AppError::internal(format!("transcript serialization: {e}")))?;
    Ok(etag::revalidated_serialized(headers, body))
}

fn complete_channel_metadata<R>(
    state: &AppState<R>,
    id: &str,
    channels: &mut [TranscriptChannelSummary],
) {
    let agent = state.config.agents.iter().find(|agent| agent.id == id);
    for channel in channels {
        if channel.parent_channel_id.is_none() {
            channel.parent_channel_id = channel
                .channel_id
                .parse::<u64>()
                .ok()
                .filter(|number| *number != 0)
                .and_then(|number| known_thread_parent(ChannelId::new(number)))
                .map(|parent| parent.to_string());
        }
        if channel.parent_channel_id.is_none()
            && let Some(name) = agent.and_then(|agent| {
                agent.channels.iter().find_map(|(_, binding)| {
                    if binding.channel_id().as_deref() == Some(channel.channel_id.as_str()) {
                        binding.channel_name()
                    } else {
                        None
                    }
                })
            })
        {
            channel.name = Some(name);
        }
    }
}

pub async fn agent_transcripts(
    State(state): State<AppState<impl Send + Sync + 'static>>,
    Path(id): Path<String>,
    Query(params): Query<TranscriptQuery>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let events = match params.events.as_deref() {
        None | Some("full") => TranscriptEventsMode::Full,
        Some("summary") => TranscriptEventsMode::Summary,
        Some(_) => {
            return Err(
                AppError::bad_request("invalid events").with_context("reason", "invalid_events")
            );
        }
    };
    let before = cursor(params.before.as_deref())?;
    let include_channels = matches!(events, TranscriptEventsMode::Summary) && before.is_none();
    let pool = agent_pool(&state, &id).await?;
    let page = list_transcripts_page_pg(
        pool,
        &id,
        TranscriptListOptions {
            limit: params.limit.unwrap_or(8),
            before,
            channel_id: params.channel_id.as_deref(),
            q: params.q.as_deref(),
            events,
        },
    )
    .await
    .map_err(|e| AppError::database(format!("transcripts: {e}")))?;
    let channels = if include_channels {
        let mut channels = list_transcript_channels_pg(pool, &id)
            .await
            .map_err(|e| AppError::database(format!("transcript channels: {e}")))?;
        complete_channel_metadata(&state, &id, &mut channels);
        Some(channels)
    } else {
        None
    };
    revalidated_json(
        &headers,
        &AgentTranscriptsResponse {
            agent_id: id,
            transcripts: page.transcripts,
            next_before: page.next_before,
            channels,
        },
    )
}

#[derive(Debug, Deserialize)]
pub struct TranscriptSearchQuery {
    #[serde(default)]
    q: String,
    agent_id: Option<String>,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
    before: Option<String>,
    limit: Option<usize>,
}

fn seoul_midnight(day: NaiveDate) -> Option<DateTime<Utc>> {
    let midnight = day.and_time(NaiveTime::MIN);
    Some(midnight.and_local_timezone(Seoul).single()?.to_utc())
}

pub async fn search_transcripts(
    State(state): State<AppState<impl Send + Sync + 'static>>,
    Query(params): Query<TranscriptSearchQuery>,
    headers: HeaderMap,
) -> AppResult<Response> {
    if params.q.trim().is_empty() {
        return Err(AppError::bad_request("q is required").with_context("reason", "empty_query"));
    }
    let before = cursor(params.before.as_deref())?;
    let deadline = transcript_search_deadline();
    let pool = match params.agent_id.as_deref() {
        Some(id) => match tokio::time::timeout_at(deadline, agent_pool(&state, id)).await {
            Ok(pool) => pool?,
            Err(_) => require_db_pool(state.pg_pool_ref())?,
        },
        None => require_db_pool(state.pg_pool_ref())?,
    };
    let page = search_transcripts_pg(
        pool,
        TranscriptSearch {
            q: &params.q,
            agent_id: params.agent_id.as_deref(),
            from: params.from.and_then(seoul_midnight),
            until: params
                .to
                .and_then(|day| day.succ_opt())
                .and_then(seoul_midnight),
            before,
            limit: params.limit.unwrap_or(20),
            deadline,
        },
        state
            .config
            .onboarding
            .effective_guild_id(&state.config.discord),
    )
    .await
    .map_err(|e| AppError::database(format!("transcript search: {e}")))?;
    revalidated_json(&headers, &page)
}

pub async fn agent_transcript_detail(
    State(state): State<AppState<impl Send + Sync + 'static>>,
    Path((id, turn_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let pool = agent_pool(&state, &id).await?;
    let transcript = get_transcript_pg(pool, &id, &turn_id)
        .await
        .map_err(|e| AppError::database(format!("transcript: {e}")))?
        .ok_or_else(|| {
            AppError::not_found("transcript not found")
                .with_context("reason", "transcript_not_found")
        })?;
    revalidated_json(&headers, &transcript)
}

const SESSION_NODE_TIMEOUT: Duration = Duration::from_secs(3);
const LIVE_SESSIONS: &str = "SELECT DISTINCT channel, provider, owner, active FROM (
        SELECT COALESCE(NULLIF(thread_channel_id::text, ''), channel_id) AS channel, provider,
               NULLIF(BTRIM(instance_id), '') AS owner,
               COALESCE(status IN ('turn_active', 'working'), FALSE) AS active
          FROM sessions WHERE agent_id = $1) s
     WHERE channel IS NOT NULL AND provider IS NOT NULL AND ($2::text IS NULL OR channel = $2)";

#[derive(Debug, Deserialize, Serialize)]
pub struct LiveTranscriptQuery {
    pub(super) channel_id: Option<String>,
    pub(super) after: Option<u64>,
}

pub trait LiveTurns: Send + Sync + 'static {
    fn live_turns(
        &self,
        provider: &ProviderKind,
        channel: u64,
        after: Option<u64>,
    ) -> impl Future<Output = (Vec<LiveTranscriptView>, Option<String>)> + Send;
}

fn forward_error((_, Json(body)): (StatusCode, Json<Value>)) -> String {
    (body["code"].as_str().unwrap_or("session_forward_failed")).to_owned()
}

async fn session_node_turns(
    context: &ForwardCallerContext,
    pool: &sqlx::PgPool,
    owner: &str,
    id: &str,
    params: &LiveTranscriptQuery,
) -> Result<(Vec<Value>, Option<String>), String> {
    let target = match session_forwarding::resolve_forward_target(context, Some(owner), pool).await
    {
        ForwardResolution::Forward(target) => target,
        ForwardResolution::Local => return Ok((Vec::new(), None)),
        ForwardResolution::Unavailable { status, body } => {
            return Err(forward_error((status, Json(body))));
        }
    };
    let endpoint = format!("/api/agents/{}/transcripts/live", encode_path_segment(id));
    let request = trusted_request(context, &target, reqwest::Method::GET, &endpoint)
        .map_err(forward_error)?
        .query(params);
    let (status, Json(mut body)) =
        forward_json_response(request, "live-transcripts", &target).await;
    if status != StatusCode::OK {
        return Err(forward_error((status, Json(body))));
    }
    let source = &body["sources"]["session_node"];
    let error = (source["status"] != "ok").then(|| {
        let code = source["error"].as_str();
        code.unwrap_or("session_forward_invalid_response")
            .to_owned()
    });
    match body["turns"].take() {
        Value::Array(turns) => Ok((turns, error)),
        _ => Err("session_forward_invalid_response".into()),
    }
}

pub async fn agent_live_transcripts(
    State(state): State<AppState<impl LiveTurns>>,
    Path(id): Path<String>,
    Query(params): Query<LiveTranscriptQuery>,
    headers: HeaderMap,
) -> AppResult<Response> {
    if params.after.is_some() && params.channel_id.is_none() {
        return Err(AppError::bad_request("after requires channel_id")
            .with_context("reason", "after_requires_channel"));
    }
    let pool = agent_pool(&state, &id).await?;
    let local = state.cluster_instance_id.as_deref();
    if let Err(refused) = session_forwarding::enforce_receiver_fence(&headers, local, local) {
        return Ok(refused.into_response());
    }
    let (turns, error) = read_live_turns(&state, pool, &id, &params, &headers).await?;
    let status = if error.is_some() { "unavailable" } else { "ok" };
    revalidated_json(
        &headers,
        &json!({
            "agent_id": id,
            "turns": turns,
            "sources": { "session_node": { "status": status, "as_of": null, "error": error } },
        }),
    )
}

pub(super) async fn show_current(
    state: &AppState<impl LiveTurns>,
    pool: &sqlx::PgPool,
    id: &str,
    headers: &HeaderMap,
    status: &mut super::AgentTurnStatus,
) {
    if let Some(channel) = status.live_channel() {
        let params = LiveTranscriptQuery {
            channel_id: Some(channel.into()),
            after: None,
        };
        if let Ok((turns, None)) = read_live_turns(state, pool, id, &params, headers).await {
            status.show_live_tools(&turns);
        }
    }
}

pub(super) async fn read_live_turns(
    state: &AppState<impl LiveTurns>,
    pool: &sqlx::PgPool,
    id: &str,
    params: &LiveTranscriptQuery,
    headers: &HeaderMap,
) -> AppResult<(Vec<Value>, Option<String>)> {
    let local = state.cluster_instance_id.as_deref();
    let sessions: Vec<(String, String, Option<String>, bool)> = sqlx::query_as(LIVE_SESSIONS)
        .bind(id)
        .bind(&params.channel_id)
        .fetch_all(pool)
        .await
        .map_err(|e| AppError::database(format!("live sessions: {e}")))?;
    let (mut here, mut elsewhere) = (BTreeSet::new(), BTreeSet::new());
    for (channel, provider, owner, active) in sessions {
        match owner.filter(|owner| local.is_some_and(|local| local != owner)) {
            None => {
                here.insert((channel, provider));
            }
            Some(owner) if active && !is_forwarded_request(headers) => {
                elsewhere.insert(owner);
            }
            Some(_) => {}
        }
    }
    let (mut local_turns, mut error) = (Vec::new(), None);
    if let Some(registry) = state.health_registry.as_ref() {
        for (channel, provider) in here {
            let (Ok(number), Some(provider)) =
                (channel.parse::<u64>(), ProviderKind::from_str(&provider))
            else {
                continue;
            };
            let (live, unreadable) = registry.live_turns(&provider, number, params.after).await;
            let owned = |live: &LiveTranscriptView| live.turn.agent_id.as_deref() == Some(id);
            local_turns.extend(live.into_iter().filter(owned));
            if let Some(detail) = unreadable {
                tracing::warn!(channel_id = number, %detail, "running turn not readable");
                error = Some("session_transcript_unreadable".to_owned());
            }
        }
    }
    fill_live_origins(pool, &mut local_turns)
        .await
        .map_err(|e| AppError::database(format!("live origins: {e}")))?;
    let mut turns: Vec<Value> = local_turns.iter().map(|live| json!(live)).collect();
    let context = ForwardCallerContext::from(state);
    let remote = futures::future::join_all(elsewhere.iter().map(|owner| {
        let read = session_node_turns(&context, pool, owner, id, params);
        tokio::time::timeout(SESSION_NODE_TIMEOUT, read)
    }));
    for answer in remote.await {
        match answer.unwrap_or_else(|_| Err("session_forward_timeout".into())) {
            Ok((remote, code)) => {
                turns.extend(remote);
                error = error.or(code);
            }
            Err(code) => error = Some(code),
        }
    }
    Ok((turns, error))
}
