use std::{collections::BTreeSet, net::SocketAddr};

use axum::{
    Json,
    extract::{ConnectInfo, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use super::{AppState, health_api::local_or_configured_control_endpoint_allowed, respond};
use crate::services::message_outbox_recovery::{
    RecoveryError, inspect_failed_rows, redrive_failed_rows,
};

const MAX_EXACT_IDS: usize = 50;

#[derive(Deserialize)]
pub struct FailedQuery {
    ids: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RedriveRequest {
    ids: Vec<i64>,
    idempotency_key: String,
    reason: String,
    #[serde(default = "default_dry_run")]
    dry_run: bool,
}

fn default_dry_run() -> bool {
    true
}

fn exact_ids(ids: Vec<i64>) -> Result<Vec<i64>, &'static str> {
    if ids.is_empty() {
        return Err("ids must contain at least one exact message_outbox id");
    }
    if ids.len() > MAX_EXACT_IDS {
        return Err("ids exceeds the maximum of 50 exact message_outbox ids");
    }
    if ids.iter().any(|id| *id <= 0) {
        return Err("ids must contain only positive message_outbox ids");
    }
    let unique: BTreeSet<_> = ids.iter().copied().collect();
    if unique.len() != ids.len() {
        return Err("ids must not contain duplicates");
    }
    Ok(unique.into_iter().collect())
}

fn query_ids(value: &str) -> Result<Vec<i64>, &'static str> {
    if value.trim().is_empty() {
        return Err("ids query parameter is required");
    }
    let parsed = value
        .split(',')
        .map(|part| part.trim().parse::<i64>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "ids must be a comma-separated list of positive integers")?;
    exact_ids(parsed)
}

#[allow(clippy::result_large_err)]
fn control_allowed(state: &AppState, peer: SocketAddr) -> Result<(), Response> {
    if local_or_configured_control_endpoint_allowed(&state.config, Some(peer)) {
        Ok(())
    } else {
        Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"ok": false, "error": "auth_token required for non-loopback host"})),
        )
            .into_response())
    }
}

fn pg_pool_unavailable() -> Response {
    respond::fail(StatusCode::SERVICE_UNAVAILABLE, "pg pool unavailable").into_response()
}

pub async fn list_failed(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(query): Query<FailedQuery>,
) -> Response {
    if let Some(response) = super::health_api::read_rejection(&state.config, peer) {
        return response;
    }
    let ids = match query_ids(&query.ids) {
        Ok(ids) => ids,
        Err(error) => return respond::fail(StatusCode::BAD_REQUEST, error).into_response(),
    };
    let Some(pool) = state.pg_pool_ref() else {
        return pg_pool_unavailable();
    };
    match inspect_failed_rows(pool, &ids).await {
        Ok(rows) => {
            let found: BTreeSet<_> = rows.iter().map(|row| row.id).collect();
            let missing_ids: Vec<_> = ids.into_iter().filter(|id| !found.contains(id)).collect();
            Json(serde_json::json!({"ok": true, "count": rows.len(), "rows": rows, "missing_ids": missing_ids})).into_response()
        }
        Err(error) => server_error(error),
    }
}

pub async fn redrive_failed(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(request): Json<RedriveRequest>,
) -> Response {
    if let Err(response) = control_allowed(&state, peer) {
        return response;
    }
    let ids = match exact_ids(request.ids) {
        Ok(ids) => ids,
        Err(error) => return respond::fail(StatusCode::BAD_REQUEST, error).into_response(),
    };
    let key = request.idempotency_key.trim();
    let reason = request.reason.trim();
    if key.is_empty() || key.len() > 128 {
        return respond::fail(
            StatusCode::BAD_REQUEST,
            "idempotency_key is required and must be at most 128 bytes",
        )
        .into_response();
    }
    if reason.is_empty() || reason.len() > 500 {
        return respond::fail(
            StatusCode::BAD_REQUEST,
            "reason is required and must be at most 500 bytes",
        )
        .into_response();
    }
    let Some(pool) = state.pg_pool_ref() else {
        return pg_pool_unavailable();
    };
    match redrive_failed_rows(pool, &ids, key, reason, request.dry_run).await {
        Ok(results) => Json(serde_json::json!({"ok": true, "dry_run": request.dry_run, "idempotency_key": key, "results": results})).into_response(),
        Err(RecoveryError::SourceNotAllowed { id, label }) => (StatusCode::CONFLICT, Json(serde_json::json!({"ok": false, "error": format!("message_outbox row {id} source `{label}` is not registered for LoopbackInternal"), "code": "source_not_allowed", "id": id}))).into_response(),
        Err(error) => server_error(error),
    }
}

fn server_error(error: RecoveryError) -> Response {
    tracing::error!(error = %error, "message_outbox recovery API failed");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({"ok": false, "error": "message_outbox recovery failed"})),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    use super::{RedriveRequest, exact_ids, query_ids};

    #[test]
    fn exact_id_contract_rejects_mass_and_ambiguous_inputs() {
        assert_eq!(
            query_ids("13651,13652,13653").unwrap(),
            vec![13651, 13652, 13653]
        );
        assert!(query_ids("").is_err());
        assert!(query_ids("all").is_err());
        assert!(exact_ids(vec![]).is_err());
        assert!(exact_ids(vec![13651, 13651]).is_err());
        assert!(exact_ids(vec![0]).is_err());
        assert!(exact_ids((1..=51).collect()).is_err());
    }

    #[test]
    fn redrive_contract_defaults_to_dry_run_and_denies_mass_field() {
        let request: RedriveRequest = serde_json::from_value(serde_json::json!({
            "ids": [13651],
            "idempotency_key": "issue-4424-v1",
            "reason": "verified incident"
        }))
        .unwrap();
        assert!(request.dry_run);
        assert!(
            serde_json::from_value::<RedriveRequest>(serde_json::json!({
                "ids": [13651], "idempotency_key": "key", "reason": "reason", "all": true
            }))
            .is_err()
        );
    }

    fn request(method: &str, uri: &str, body: &str, peer: &str) -> Request<Body> {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        request.extensions_mut().insert(axum::extract::ConnectInfo(
            peer.parse::<std::net::SocketAddr>().unwrap(),
        ));
        request
    }

    fn app(config: crate::config::Config) -> axum::Router {
        let tx = crate::eventbus::new_broadcast();
        let buffer = crate::eventbus::spawn_batch_flusher(tx.clone());
        crate::server::routes::api_router_with_pg(config, tx, buffer, None, None)
    }

    #[tokio::test]
    async fn protected_message_outbox_routes_are_registered_contract() {
        async fn status_and_json(
            response: axum::response::Response,
        ) -> (StatusCode, serde_json::Value) {
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            (status, serde_json::from_slice(&body).unwrap())
        }

        let unavailable = status_and_json(super::pg_pool_unavailable()).await;
        assert_eq!(
            unavailable,
            (
                StatusCode::SERVICE_UNAVAILABLE,
                serde_json::json!({"ok": false, "error": "pg pool unavailable"}),
            )
        );

        let router = app(crate::config::Config::default());
        let peer = "127.0.0.1:8791";
        for (method, uri, body) in [
            ("GET", "/message-outbox/failed?ids=13651,13652,13653", ""),
            (
                "POST",
                "/message-outbox/failed/redrive",
                r#"{"ids":[13651],"idempotency_key":"issue-4424-v1","reason":"verified"}"#,
            ),
        ] {
            let response = router
                .clone()
                .oneshot(request(method, uri, body, peer))
                .await
                .unwrap();
            assert_eq!(
                status_and_json(response).await,
                unavailable,
                "{method} {uri}"
            );
        }

        let invalid = router
            .oneshot(request("GET", "/message-outbox/failed?ids=0", "", peer))
            .await
            .unwrap();
        assert_eq!(
            status_and_json(invalid).await,
            (
                StatusCode::BAD_REQUEST,
                serde_json::json!({"ok": false, "error": "ids must contain only positive message_outbox ids"}),
            )
        );
    }
}
