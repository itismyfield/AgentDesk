use adk_discord::services::discord::session_runtime::known_thread_parent;
use adk_runtime::services::transcript_view::{
    TranscriptChannelSummary, TranscriptCursor, TranscriptEventsMode, TranscriptListOptions,
    get_transcript_pg, list_transcript_channels_pg, list_transcripts_page_pg,
};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, header},
    response::{IntoResponse, Response},
};
use poise::serenity_prelude::ChannelId;
use serde::{Deserialize, Serialize};

use super::super::{etag, respond::require_db_pool};
use crate::app_state::AppState;
use crate::error::{AppError, AppResult};
use crate::services::agents::{query::agent_exists_pg, serialization::AgentTranscriptsResponse};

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

fn revalidated_json(headers: &HeaderMap, value: &impl Serialize) -> AppResult<Response> {
    let body = serde_json::to_string(value)
        .map_err(|e| AppError::internal(format!("transcript serialization: {e}")))?;
    let mut response = etag::revalidate(headers, &etag::json_etag(&body), || {
        ([(header::CONTENT_TYPE, "application/json")], body).into_response()
    });
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    Ok(response)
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
    let before = params
        .before
        .as_deref()
        .map(|value| {
            TranscriptCursor::decode(value).ok_or_else(|| {
                AppError::bad_request("invalid cursor").with_context("reason", "invalid_cursor")
            })
        })
        .transpose()?;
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
