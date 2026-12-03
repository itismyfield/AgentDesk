use std::time::Instant;

use axum::{
    Json,
    extract::{Query, State, rejection::QueryRejection},
};
use serde::{Deserialize, Serialize};

use super::AppState;
use crate::{
    db::{
        agent_read::search_agents,
        campaigns::search_legacy_campaigns,
        kanban_cards::{search_cards, search_pull_requests},
        search::KIND_LIMIT,
        server_campaigns::search_server_campaigns,
    },
    domain::tool_text::redact_sensitive_for_placeholder,
    error::{AppError, AppResult, ErrorCode},
    services::routines::search::search_routines,
    utils::redact::redact_known_secrets,
};

const TOTAL_LIMIT: usize = 30;

#[derive(Deserialize)]
pub(super) struct SearchQuery {
    q: Option<String>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Agent,
    Campaign,
    Card,
    Pr,
    Routine,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum CampaignSource {
    Legacy,
    Server,
}

#[derive(Serialize)]
struct SearchHit {
    kind: Kind,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<CampaignSource>,
    id: String,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    number: Option<i64>,
}

#[derive(Serialize)]
pub(super) struct SearchResponse {
    results: Vec<SearchHit>,
}

fn redact(value: &str) -> String {
    redact_sensitive_for_placeholder(&redact_known_secrets(value))
}

fn database_error() -> AppError {
    AppError::internal("search database unavailable").with_code(ErrorCode::Database)
}

pub(super) async fn get(
    State(state): State<AppState>,
    query: Result<Query<SearchQuery>, QueryRejection>,
) -> AppResult<Json<SearchResponse>> {
    let started = Instant::now();
    let Query(query) = query.map_err(|_| AppError::bad_request("invalid search query"))?;
    let term = query.q.as_deref().unwrap_or_default().trim();
    if term.is_empty() {
        return Ok(Json(SearchResponse { results: vec![] }));
    }
    if term.contains('\0') {
        return Err(AppError::bad_request("invalid search query"));
    }
    let pool = state.pg_pool_ref().ok_or_else(database_error)?;
    let (agents, legacy, server, cards, prs, routines) = tokio::try_join!(
        search_agents(pool, term),
        search_legacy_campaigns(pool, term),
        search_server_campaigns(pool, term),
        search_cards(pool, term),
        search_pull_requests(pool, term),
        search_routines(pool, term),
    )
    .map_err(|_| database_error())?;

    // Stable ranking retains source order and each query's ID ordering for ties.
    let mut candidates: Vec<_> = [
        (Kind::Agent, None, agents),
        (Kind::Campaign, Some(CampaignSource::Legacy), legacy),
        (Kind::Campaign, Some(CampaignSource::Server), server),
        (Kind::Card, None, cards),
        (Kind::Pr, None, prs),
        (Kind::Routine, None, routines),
    ]
    .into_iter()
    .flat_map(|(kind, source, rows)| rows.into_iter().map(move |row| (kind, source, row)))
    .collect();
    candidates.sort_by_key(|(_, _, row)| row.rank);

    let mut counts = [0; Kind::Routine as usize + 1];
    let results: Vec<_> = candidates
        .into_iter()
        .filter(|(kind, _, _)| {
            let count = &mut counts[*kind as usize];
            *count += 1;
            *count <= KIND_LIMIT
        })
        .take(TOTAL_LIMIT)
        .map(|(kind, source, row)| SearchHit {
            kind,
            source,
            id: redact(&row.id),
            title: redact(&row.title),
            status: row.status.as_deref().map(redact),
            repo: row.repo.as_deref().map(redact),
            number: row.number,
        })
        .collect();
    tracing::debug!(
        elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0,
        result_count = results.len(),
        "dashboard search completed"
    );
    Ok(Json(SearchResponse { results }))
}
