use axum::{
    Json,
    extract::{Path, Query, State, rejection::JsonRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::AppState;
mod dashboard_response;
pub(super) mod deploy_checks;
use crate::db::campaigns::issue_sync::drift_entries;
use crate::db::campaigns::stale::{closed_issue_waits, open_issues_without_node, stale_nodes};
use crate::db::campaigns::{self, CampaignError, CampaignInput};
use crate::error::{AppError, AppResult, ErrorCode};
use dashboard_response::{
    CampaignDetailResponse, CampaignDigestListResponse, CampaignListResponse, CampaignStaleResponse,
};

/// A ledger write carries the whole DAG, so campaign routes need far more than the
/// axum default body limit; below it every checkpoint write is refused.
pub const LEDGER_BODY_LIMIT_BYTES: usize = 16 * 1024 * 1024;

/// Replaces the plain-text limit rejection with the limit that was hit and the remedy.
pub async fn body_limit_envelope(response: Response) -> Response {
    if response.status() != StatusCode::PAYLOAD_TOO_LARGE {
        return response;
    }
    AppError::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        ErrorCode::Validation,
        format!(
            "campaign request body exceeds the {LEDGER_BODY_LIMIT_BYTES} byte ledger limit; \
             split the campaign, or keep the bulky evidence in a durable external artifact and \
             store only its reference. Revision history is pruned and cannot hold it."
        ),
    )
    .with_context("limit_bytes", LEDGER_BODY_LIMIT_BYTES)
    .into_response()
}

#[derive(Deserialize)]
struct ReadOnlyPriority {
    #[serde(default, deserialize_with = "present")]
    launch_order: bool,
    #[serde(default, deserialize_with = "present")]
    priority_stall: bool,
}

fn present<'de, D: serde::Deserializer<'de>>(input: D) -> Result<bool, D::Error> {
    serde::de::IgnoredAny::deserialize(input).map(|_| true)
}

impl ReadOnlyPriority {
    fn reject(&self) -> AppResult<()> {
        if self.launch_order || self.priority_stall {
            return Err(error(CampaignError::Unprocessable(
                "launch_order and priority_stall are read-only campaign fields".into(),
            )));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
pub struct CreateCampaign {
    pub id: Option<String>,
    #[serde(flatten)]
    read_only_priority: ReadOnlyPriority,
    #[serde(flatten)]
    pub campaign: CampaignInput,
}

#[derive(Deserialize)]
pub struct ReplaceCampaign {
    pub expected_revision: i64,
    /// Set on summary-view copies; saving one would clear the node fields it left out.
    #[serde(default)]
    pub nodes_partial: bool,
    #[serde(flatten)]
    read_only_priority: ReadOnlyPriority,
    #[serde(flatten)]
    pub campaign: CampaignInput,
}

#[derive(Deserialize)]
pub struct PatchCampaignNode {
    pub expected_revision: i64,
    #[serde(flatten)]
    pub fields: serde_json::Map<String, Value>,
}

#[derive(Default, Deserialize)]
pub struct ListQuery {
    pub limit: Option<u32>,
    pub offset: Option<u32>,
    #[serde(default)]
    pub view: ListView,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ListView {
    #[default]
    Full,
    /// Drops the node fields only the task details show; the detail GET stays full.
    Summary,
    /// Returns home progress counts and pending approvals.
    Digest,
}

/// Most of a ledger's bytes; a summary campaign carries `nodes_partial: true` instead.
const SUMMARY_OMITTED_NODE_FIELDS: [&str; 4] =
    ["details", "evidence", "evidence_records", "findings"];

fn project_summary(body: &mut Value) {
    for campaign in body["campaigns"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .filter_map(Value::as_object_mut)
    {
        let nodes = campaign.get_mut("nodes").and_then(Value::as_array_mut);
        for node in nodes.into_iter().flatten().filter_map(Value::as_object_mut) {
            for field in SUMMARY_OMITTED_NODE_FIELDS {
                node.remove(field);
            }
        }
        campaign.insert("nodes_partial".into(), Value::Bool(true));
    }
}

fn error(error: CampaignError) -> AppError {
    match error {
        CampaignError::Validation(message) => AppError::bad_request(message),
        CampaignError::Unprocessable(message) => AppError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            ErrorCode::Validation,
            message,
        ),
        CampaignError::NotFound => AppError::not_found("campaign not found"),
        CampaignError::Conflict => {
            AppError::conflict("campaign revision conflict; reload before retrying")
        }
        CampaignError::Database(error) => {
            tracing::error!(%error, "campaign ledger database operation failed");
            AppError::internal("campaign ledger database operation failed")
                .with_code(ErrorCode::Database)
        }
    }
}

pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> AppResult<Response> {
    let limit = i64::from(query.limit.unwrap_or(100).clamp(1, 500));
    let offset = i64::from(query.offset.unwrap_or(0));
    let pool = state.require_pg_pool()?;
    let body = match query.view {
        ListView::Digest => response_value(CampaignDigestListResponse {
            campaigns: campaigns::list_digest(pool, limit, offset)
                .await
                .map_err(error)?,
            limit,
            offset,
        })?,
        ListView::Full | ListView::Summary => {
            let mut body = response_value(list_with_live(pool, limit, offset).await?)?;
            if query.view == ListView::Summary {
                project_summary(&mut body);
            }
            body
        }
    };
    Ok(revalidated_json(&headers, &body))
}

async fn list_with_live(
    pool: &sqlx::PgPool,
    limit: i64,
    offset: i64,
) -> AppResult<CampaignListResponse> {
    let campaigns = campaigns::list(pool, limit, offset).await.map_err(error)?;
    let live = campaigns::live_status(pool, &campaigns)
        .await
        .map_err(error)?;
    let issue_drift = campaigns
        .iter()
        .filter_map(|campaign| {
            let entries = drift_entries(campaign);
            (!entries.is_empty()).then(|| (campaign.id.clone(), entries))
        })
        .collect();
    let now = chrono::Utc::now();
    let closed = closed_issue_waits(pool, &campaigns).await.map_err(error)?;
    let (without_node, refreshed_at) = open_issues_without_node(pool).await.map_err(error)?;
    let nodes = campaigns
        .iter()
        .filter_map(|campaign| {
            let entries = stale_nodes(campaign, now, &closed);
            (!entries.is_empty()).then(|| (campaign.id.clone(), entries))
        })
        .collect();
    Ok(CampaignListResponse {
        campaigns,
        live,
        issue_drift,
        stale: CampaignStaleResponse {
            nodes,
            open_issues_without_node: without_node,
            open_issues_refreshed_at: refreshed_at,
        },
        limit,
        offset,
    })
}

pub async fn get(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let pool = state.require_pg_pool()?;
    let campaign = campaigns::get(pool, &id).await.map_err(error)?;
    let mut live = campaigns::live_status(pool, std::slice::from_ref(&campaign))
        .await
        .map_err(error)?;
    let live = live.remove(&campaign.id).unwrap_or_default();
    let issue_drift = drift_entries(&campaign);
    let closed = closed_issue_waits(pool, std::slice::from_ref(&campaign))
        .await
        .map_err(error)?;
    let stale = stale_nodes(&campaign, chrono::Utc::now(), &closed);
    let (launch_order, priority_stall) = campaigns::priority::project(&campaign, &stale);
    let body = response_value(CampaignDetailResponse {
        campaign: &campaign,
        live,
        issue_drift,
        stale: &stale,
        launch_order,
        priority_stall,
    })?;
    Ok(revalidated_json(&headers, &body))
}

fn response_value(value: impl Serialize) -> AppResult<Value> {
    serde_json::to_value(value).map_err(|error| {
        tracing::error!(%error, "campaign response serialization failed");
        AppError::internal("campaign response serialization failed")
    })
}

/// `live` and `issue_drift` change without a new revision, so the ETag hashes the whole body.
fn revalidated_json(headers: &HeaderMap, body: &Value) -> Response {
    let body = body.to_string();
    let etag = super::etag::json_etag(&body);
    let mut response = super::etag::revalidate(headers, &etag, || {
        ([(header::CONTENT_TYPE, "application/json")], body).into_response()
    });
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

pub async fn history(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    Ok(Json(
        json!({ "revisions": campaigns::history(state.require_pg_pool()?, &id).await.map_err(error)? }),
    ))
}

fn ledger_body<T>(body: Result<Json<T>, JsonRejection>) -> AppResult<T> {
    body.map(|Json(body)| body)
        .map_err(|rejection| match rejection {
            JsonRejection::JsonDataError(error) => AppError::bad_request(error.body_text()),
            other => AppError::new(other.status(), ErrorCode::Validation, other.body_text()),
        })
}

pub async fn create(
    State(state): State<AppState>,
    body: Result<Json<CreateCampaign>, JsonRejection>,
) -> AppResult<(StatusCode, Json<Value>)> {
    let body = ledger_body(body)?;
    body.read_only_priority.reject()?;
    let id = body.id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let pool = state.require_pg_pool()?;
    let targets = crate::server::campaign_deploy_checks::targets(
        &state.config,
        state.cluster_instance_id.as_deref(),
    );
    let campaign = campaigns::create_with_deploy_targets(pool, id, body.campaign, &targets)
        .await
        .map_err(error)?;
    Ok((StatusCode::CREATED, Json(json!({ "campaign": campaign }))))
}

pub async fn replace(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Result<Json<ReplaceCampaign>, JsonRejection>,
) -> AppResult<Json<Value>> {
    let body = ledger_body(body)?;
    body.read_only_priority.reject()?;
    if body.nodes_partial {
        return Err(AppError::bad_request(
            "summary view documents cannot be saved; GET /api/campaigns/{id} first",
        ));
    }
    replace_campaign(&state, &id, body.expected_revision, body.campaign).await
}

/// Responds with JSON like every other campaign route, so clients parse one body shape.
pub async fn delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let revisions = campaigns::delete(state.require_pg_pool()?, &id)
        .await
        .map_err(|e| match e {
            CampaignError::Conflict => AppError::conflict(
                "active campaign or unresolved deploy verification cannot be deleted",
            ),
            other => error(other),
        })?;
    Ok(Json(
        json!({ "deleted": id, "deleted_revisions": revisions }),
    ))
}

pub async fn get_node(
    State(state): State<AppState>,
    Path((id, node_id)): Path<(String, String)>,
) -> AppResult<Json<Value>> {
    let campaign = campaigns::get(state.require_pg_pool()?, &id)
        .await
        .map_err(error)?;
    let node = campaign
        .nodes
        .into_iter()
        .find(|node| node.input.id == node_id)
        .ok_or_else(|| AppError::not_found("campaign node not found"))?;
    Ok(Json(json!({ "node": node })))
}

pub async fn patch_node(
    State(state): State<AppState>,
    Path((id, node_id)): Path<(String, String)>,
    Json(body): Json<PatchCampaignNode>,
) -> AppResult<Json<Value>> {
    let pool = state.require_pg_pool()?;
    let mut campaign = campaigns::get(pool, &id).await.map_err(error)?;
    if campaign.revision != body.expected_revision {
        return Err(error(CampaignError::Conflict));
    }
    let node = campaign
        .nodes
        .iter_mut()
        .find(|node| node.input.id == node_id)
        .ok_or_else(|| AppError::not_found("campaign node not found"))?;
    let Value::Object(mut merged) = json!(&node.input) else {
        return Err(AppError::internal("invalid stored campaign node"));
    };
    for (field, value) in body.fields {
        if field == "deploy_verification" || field == "launch_order" || field == "priority_stall" {
            return Err(error(CampaignError::Unprocessable(format!(
                "read-only node field: {field}"
            ))));
        }
        let priority_field = campaigns::priority::is_field(&field);
        if field == "id"
            || (!priority_field && field != "deploy_target" && !merged.contains_key(&field))
        {
            return Err(AppError::bad_request(format!(
                "unknown or read-only node field: {field}"
            )));
        }
        // Missing fields keep stored values; explicit null uses the node type's empty default.
        if value.is_null() && !priority_field {
            merged.remove(&field);
        } else {
            merged.insert(field, value);
        }
    }
    node.input = serde_json::from_value(Value::Object(merged))
        .map_err(|error| AppError::bad_request(format!("invalid node patch: {error}")))?;
    let input = CampaignInput {
        title: campaign.title,
        description: campaign.description,
        status: campaign.status,
        round: campaign.round,
        auto_queue: Some(campaign.auto_queue),
        nodes: campaign.nodes.into_iter().map(|node| node.input).collect(),
    };
    replace_campaign(&state, &id, body.expected_revision, input).await
}

async fn replace_campaign(
    state: &AppState,
    id: &str,
    expected_revision: i64,
    input: CampaignInput,
) -> AppResult<Json<Value>> {
    let pool = state.require_pg_pool()?;
    let targets = crate::server::campaign_deploy_checks::targets(
        &state.config,
        state.cluster_instance_id.as_deref(),
    );
    let campaign =
        campaigns::replace_with_deploy_targets(pool, id, expected_revision, input, &targets)
            .await
            .map_err(error)?;
    Ok(Json(json!({ "campaign": campaign })))
}

#[cfg(test)]
mod tests {
    mod patch_tests;

    use super::*;
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::{Method, Request, header},
    };
    use std::sync::Arc;
    use tower::ServiceExt;

    #[test]
    fn campaign_list_dto_keeps_full_fields_and_only_projects_summary_nodes() {
        let time = "2026-09-20T00:00:00Z";
        let campaign = serde_json::from_value(json!({
            "id": "campaign",
            "title": "Campaign",
            "description": "",
            "status": "active",
            "round": 1,
            "revision": 7,
            "created_at": time,
            "updated_at": time,
            "nodes": [{
                "id": "node", "title": "Node", "status": "pending", "stage": "review",
                "round": 1, "updated_at": time, "details": "hidden in summary",
            }],
        }))
        .unwrap();
        let full = response_value(CampaignListResponse {
            campaigns: vec![campaign],
            live: Default::default(),
            issue_drift: Default::default(),
            stale: CampaignStaleResponse {
                nodes: Default::default(),
                open_issues_without_node: Vec::new(),
                open_issues_refreshed_at: Default::default(),
            },
            limit: 100,
            offset: 0,
        })
        .unwrap();
        assert_eq!(full["live"], json!({}));
        assert_eq!(full["issue_drift"], json!({}));
        assert_eq!(
            full["campaigns"][0]["nodes"][0]["details"],
            "hidden in summary"
        );
        let mut summary = full.clone();
        project_summary(&mut summary);
        let mut list_item = summary["campaigns"][0].as_object().unwrap().clone();
        assert_eq!(list_item.remove("nodes_partial"), Some(json!(true)));
        let nodes = list_item
            .get_mut("nodes")
            .and_then(Value::as_array_mut)
            .unwrap();
        let node = nodes[0].as_object_mut().unwrap();
        for field in SUMMARY_OMITTED_NODE_FIELDS {
            assert_eq!(
                node.insert(
                    field.into(),
                    full["campaigns"][0]["nodes"][0][field].clone()
                ),
                None
            );
        }
        summary["campaigns"][0] = Value::Object(list_item);
        assert_eq!(summary, full);
    }

    fn router_with_pool(pool: Option<sqlx::PgPool>) -> Router {
        let mut config = crate::config::Config::default();
        config.server.auth_token = Some("campaign-test-token".into());
        let broadcast_tx = crate::eventbus::new_broadcast();
        let state = AppState {
            pg_pool: pool,
            config: Arc::new(config),
            batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
            broadcast_tx,
            health_registry: None,
            cluster_instance_id: None,
        };
        super::super::domains::admin::router(state.clone()).with_state(state)
    }

    /// Sends `filler_bytes` of JSON payload to the ledger PUT and returns the raw response.
    async fn put_ledger_payload(app: &Router, filler_bytes: usize) -> (StatusCode, Vec<u8>) {
        let body = format!(
            r#"{{"expected_revision":1,"title":"size probe","status":"active","round":1,"nodes":[],"description":"{}"}}"#,
            "x".repeat(filler_bytes)
        );
        let request = Request::builder()
            .method(Method::PUT)
            .uri("/campaigns/size-probe")
            .header(header::AUTHORIZATION, "Bearer campaign-test-token")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 64 * 1024 * 1024)
            .await
            .unwrap()
            .to_vec();
        (status, bytes)
    }

    fn app(pool: sqlx::PgPool) -> Router {
        let mut config = crate::config::Config::default();
        config.server.auth_token = Some("campaign-test-token".into());
        let broadcast_tx = crate::eventbus::new_broadcast();
        let state = AppState {
            pg_pool: Some(pool),
            config: Arc::new(config),
            batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
            broadcast_tx,
            health_registry: None,
            cluster_instance_id: None,
        };
        super::super::domains::admin::router(state.clone()).with_state(state)
    }

    async fn request(
        app: &Router,
        method: Method,
        path: &str,
        body: Option<Value>,
        auth: bool,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder().method(method).uri(path);
        if auth {
            request = request.header(header::AUTHORIZATION, "Bearer campaign-test-token");
        }
        let body = match body {
            Some(body) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(body.to_string())
            }
            None => Body::empty(),
        };
        let response = app
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1_000_000).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn postgres_campaign_http_auth_conflict_and_history_pg() {
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let app = app(pool.clone());
        let body = json!({"id": "api-test", "title": "API checkpoint", "status": "active", "round": 1, "nodes": []});
        assert_eq!(
            request(&app, Method::GET, "/campaigns", None, false)
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            request(&app, Method::POST, "/campaigns", Some(body.clone()), false)
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        let (status, created) = request(&app, Method::POST, "/campaigns", Some(body), true).await;
        assert_eq!(status, StatusCode::CREATED);
        let mut update = created["campaign"].clone();
        update["expected_revision"] = json!(1);
        update["status"] = json!("paused");
        let (status, updated) = request(
            &app,
            Method::PUT,
            "/campaigns/api-test",
            Some(update.clone()),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(updated["campaign"]["revision"], 2);
        assert_eq!(
            request(&app, Method::PUT, "/campaigns/api-test", Some(update), true)
                .await
                .0,
            StatusCode::CONFLICT
        );
        let (_, history) =
            request(&app, Method::GET, "/campaigns/api-test/history", None, true).await;
        assert_eq!(history["revisions"].as_array().unwrap().len(), 2);
        let mut opt_in = updated["campaign"].clone();
        opt_in["expected_revision"] = json!(2);
        opt_in["status"] = json!("active");
        opt_in["auto_queue"] = json!(true);
        let (status, saved) =
            request(&app, Method::PUT, "/campaigns/api-test", Some(opt_in), true).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(saved["campaign"]["auto_queue"], true);
        assert_eq!(
            request(&app, Method::GET, "/campaigns/absent", None, true)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        drop(app);
        pool.close().await;
        fixture.drop().await;
    }

    #[tokio::test]
    async fn postgres_campaign_delete_refuses_active_and_removes_history_pg() {
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let app = app(pool.clone());
        for seed in [
            "INSERT INTO kanban_cards (id, title, status, repo_id, github_issue_number) \
             VALUES ('card-7', 'Seven', 'in_progress', 'owner/repo', 7)",
            "INSERT INTO issue_specs (issue_id, card_id, repo_id, issue_number) \
             VALUES ('owner/repo#7', 'card-7', 'owner/repo', 7)",
        ] {
            sqlx::query(seed).execute(&pool).await.unwrap();
        }
        let node = json!({"id": "n1", "title": "Linked", "status": "pending", "stage": "implement",
                          "round": 1, "issue_url": "https://github.com/owner/repo/issues/7"});
        for (id, status) in [("gone", "paused"), ("kept", "paused"), ("live", "active")] {
            let body =
                json!({"id": id, "title": id, "status": status, "round": 1, "nodes": [node]});
            let (status, _) = request(&app, Method::POST, "/campaigns", Some(body), true).await;
            assert_eq!(status, StatusCode::CREATED);
        }
        let update = json!({"expected_revision": 1, "title": "gone v2", "status": "paused",
                            "round": 1, "nodes": [node]});
        let (status, _) = request(&app, Method::PUT, "/campaigns/gone", Some(update), true).await;
        assert_eq!(status, StatusCode::OK);
        let linked = || {
            sqlx::query_scalar::<_, String>(
                "SELECT concat_ws('|', (SELECT string_agg(id, ',' ORDER BY id) FROM kanban_cards), \
                 (SELECT string_agg(issue_id || ':' || card_id, ',' ORDER BY issue_id) \
                  FROM issue_specs))",
            )
            .fetch_one(&pool)
        };
        let before = linked().await.unwrap();
        assert_eq!(before, "card-7|owner/repo#7:card-7");
        let rows = |id: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, i64>(
                    "SELECT (SELECT COUNT(*) FROM campaigns WHERE id = $1) \
                     + (SELECT COUNT(*) FROM campaign_revisions WHERE campaign_id = $1)",
                )
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        let (status, body) = request(&app, Method::DELETE, "/campaigns/gone", None, true).await;
        let deleted = json!({"deleted": "gone", "deleted_revisions": 2});
        assert_eq!((status, body), (StatusCode::OK, deleted));
        assert_eq!((rows("gone").await, rows("kept").await), (0, 2));
        assert_eq!(linked().await.unwrap(), before);
        let (status, _) = request(&app, Method::DELETE, "/campaigns/live", None, true).await;
        assert_eq!((status, rows("live").await), (StatusCode::CONFLICT, 2));
        let (status, _) = request(&app, Method::DELETE, "/campaigns/gone", None, true).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        drop(app);
        pool.close().await;
        fixture.drop().await;
    }

    #[tokio::test]
    async fn postgres_campaign_api_reports_completed_nodes_with_open_issues_pg() {
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let app = app(pool.clone());
        let issue = |number: i64| format!("https://github.com/owner/repo/issues/{number}");
        let node = |id: &str, status: &str, number: i64| {
            json!({"id": id, "title": id, "status": status, "stage": "merged", "round": 1,
                   "issue_url": issue(number)})
        };
        let body = json!({"id": "drift", "title": "Drift", "status": "active", "round": 1,
                          "nodes": [node("bundled", "completed", 61), node("open-work", "running", 62)]});
        assert_eq!(
            request(&app, Method::POST, "/campaigns", Some(body), true)
                .await
                .0,
            StatusCode::CREATED
        );
        // A bundle PR that only mentioned (#61) left the issue open; reading it needs no GitHub call.
        let open = |number: i64| crate::github::sync::GhIssue {
            number,
            state: "OPEN".into(),
            title: format!("issue {number}"),
            labels: Vec::new(),
            body: None,
            url: Some(issue(number)),
            closed_at: None,
            closed_by_pull_requests_references: Vec::new(),
        };
        crate::github::sync::sync_github_issues_for_repo_pg(
            &pool,
            "Owner/Repo",
            &[open(61), open(62)],
        )
        .await
        .expect("github sync");

        let (status, single) = request(&app, Method::GET, "/campaigns/drift", None, true).await;
        assert_eq!(status, StatusCode::OK);
        let drift = single["issue_drift"].as_array().expect("drift list");
        assert_eq!(drift.len(), 1, "{drift:?}");
        assert_eq!(drift[0]["node_id"], "bundled");
        assert_eq!(drift[0]["reason"], "open_issue");
        assert_eq!(drift[0]["issue_url"], issue(61));
        let (_, listed) = request(&app, Method::GET, "/campaigns", None, true).await;
        assert_eq!(listed["issue_drift"]["drift"][0]["node_id"], "bundled");

        // Relinking the node to another issue drops the report about the old one.
        let mut relinked = single["campaign"].clone();
        relinked["expected_revision"] = single["campaign"]["revision"].clone();
        relinked["nodes"][0]["issue_url"] = json!(issue(63));
        assert_eq!(
            request(&app, Method::PUT, "/campaigns/drift", Some(relinked), true)
                .await
                .0,
            StatusCode::OK
        );
        let (_, after) = request(&app, Method::GET, "/campaigns/drift", None, true).await;
        assert_eq!(after["issue_drift"], json!([]));
        drop(app);
        pool.close().await;
        fixture.drop().await;
    }

    #[tokio::test]
    async fn ledger_put_over_the_limit_reports_the_limit_and_the_remedy() {
        let app = router_with_pool(None);
        let (status, bytes) = put_ledger_payload(&app, LEDGER_BODY_LIMIT_BYTES + 1).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        let payload: Value = serde_json::from_slice(&bytes)
            .expect("an over-limit ledger write must answer with the JSON error envelope");
        assert_eq!(
            payload["context"]["limit_bytes"],
            json!(LEDGER_BODY_LIMIT_BYTES)
        );
        let message = payload["error"].as_str().unwrap_or_default();
        assert!(
            message.contains(&LEDGER_BODY_LIMIT_BYTES.to_string()) && message.contains("split"),
            "the rejection must name the limit and a non-lossy remedy, got {message}"
        );
        assert!(
            !message.contains("to history"),
            "pruned history cannot be offered as somewhere to move evidence, got {message}"
        );
    }

    #[tokio::test]
    async fn postgres_ledger_round_trips_a_document_past_the_axum_default_limit_pg() {
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let app = router_with_pool(Some(pool.clone()));
        let created = json!({"id": "oversize", "title": "Oversize ledger", "status": "active",
                             "round": 1, "nodes": []});
        assert_eq!(
            request(&app, Method::POST, "/campaigns", Some(created), true)
                .await
                .0,
            StatusCode::CREATED
        );

        // Past axum's 2 MiB default, so a pass here proves the raised limit carries a
        // real document through parse, validation and persistence, not merely past the layer.
        let bulk = "d".repeat(3 * 1024 * 1024);
        let update = json!({"expected_revision": 1, "title": "Oversize ledger", "status": "active",
                            "round": 1,
                            "nodes": [{"id": "bulky", "title": "Bulky node", "status": "pending",
                                       "stage": "implement", "round": 1, "details": bulk.clone()}]});
        let body = serde_json::to_vec(&update).expect("serialize oversize body");
        assert!(
            body.len() > 2 * 1024 * 1024,
            "probe must exceed the axum default"
        );
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/campaigns/oversize")
                    .header(header::AUTHORIZATION, "Bearer campaign-test-token")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        let stored = crate::db::campaigns::get(&pool, "oversize")
            .await
            .expect("stored oversize campaign");
        assert_eq!(stored.revision, 2);
        assert_eq!(stored.nodes[0].input.details, bulk);
        pool.close().await;
        fixture.drop().await;
    }

    #[tokio::test]
    async fn postgres_campaign_list_summary_drops_node_details_and_revalidates_pg() {
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let app = app(pool.clone());
        let node = json!({"id": "n1", "title": "Task", "status": "pending", "stage": "implement", "round": 1,
            "summary": "gist", "details": "long notes", "evidence": ["cargo test"], "findings": ["P2"],
            "acceptance": ["done"], "evidence_records": [{"summary": "CI", "result": "Passed"}]});
        let body = json!({"id": "summary", "title": "Summary", "status": "active", "round": 1, "nodes": [node]});
        assert_eq!(
            request(&app, Method::POST, "/campaigns", Some(body), true)
                .await
                .0,
            StatusCode::CREATED
        );

        let (status, summary) =
            request(&app, Method::GET, "/campaigns?view=summary", None, true).await;
        assert_eq!(status, StatusCode::OK);
        let listed = &summary["campaigns"][0];
        assert_eq!(listed["nodes_partial"], true);
        let node = listed["nodes"][0].as_object().unwrap();
        for field in SUMMARY_OMITTED_NODE_FIELDS {
            assert!(!node.contains_key(field), "summary keeps {field}");
        }
        assert_eq!(node["summary"], "gist");
        assert_eq!(node["acceptance"], json!(["done"]));

        let mut resave = listed.clone();
        resave["expected_revision"] = listed["revision"].clone();
        let (status, _) =
            request(&app, Method::PUT, "/campaigns/summary", Some(resave), true).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "a summary copy is not saved"
        );

        let (_, full) = request(&app, Method::GET, "/campaigns", None, true).await;
        assert!(full["campaigns"][0].get("nodes_partial").is_none());
        assert_eq!(full["campaigns"][0]["nodes"][0]["details"], "long notes");

        let list_get = |view: &'static str, tag: Option<String>| {
            let app = app.clone();
            async move {
                let mut request = Request::builder()
                    .uri(format!("/campaigns?view={view}"))
                    .header(header::AUTHORIZATION, "Bearer campaign-test-token");
                if let Some(tag) = tag {
                    request = request.header(header::IF_NONE_MATCH, tag);
                }
                let response = app
                    .oneshot(request.body(Body::empty()).unwrap())
                    .await
                    .unwrap();
                (
                    response.status(),
                    response.headers().get(header::ETAG).cloned(),
                )
            }
        };
        assert_eq!(list_get("bogus", None).await.0, StatusCode::BAD_REQUEST);
        let (_, etag) = list_get("summary", None).await;
        let etag = etag.expect("list etag").to_str().unwrap().to_string();
        assert_eq!(
            list_get("summary", Some(etag)).await.0,
            StatusCode::NOT_MODIFIED
        );
        pool.close().await;
        fixture.drop().await;
    }

    #[tokio::test]
    async fn postgres_campaign_list_digest_preserves_home_counts_and_approvals_pg() {
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let app = app(pool.clone());
        let node = |id: &str, status: &str, stage: &str| {
            let mut node =
                json!({"id": id, "title": id, "status": status, "stage": stage, "round": 1});
            if status == "blocked" {
                node["wait"] = json!({"kind": "human", "ref": "approver decides"});
                node["due_at"] = json!("2999-01-01T00:00:00Z");
            }
            node
        };
        let mut current = node("current", "running", "리뷰 → 착지 승인 대기 -> → ");
        current["title"] = json!("Ready for landing");
        current["assignee"] = json!("worker");
        current["issue_url"] = json!("https://github.com/example/project/issues/42");
        current["details"] = json!("Long task notes");
        let mut next_action = node("next-action", "failed", "review");
        next_action["next_action"] = json!("review -> AWAITING\u{a0}USER APPROVAL");
        let mut blocker = node("blocker", "pending", "review");
        blocker["blocker"] = json!("리뷰 -> 결정 포럼 승인 대기");
        let old = json!({"id": "older", "title": "Closed", "status": "cancelled", "round": 1,
            "nodes": [node("closed-approval", "blocked", "awaiting human approval")]});
        assert_eq!(
            request(&app, Method::POST, "/campaigns", Some(old), true)
                .await
                .0,
            StatusCode::CREATED
        );
        let input = json!({"id": "digest", "title": "Digest", "status": "paused", "round": 1,
        "auto_queue": true, "nodes": [
            current,
            node("past", "blocked", "착지 승인 대기 → review -> done"),
            node("completed", "completed", "awaiting landing approval"),
            node("skipped", "skipped", "사용자 승인 대기"),
            next_action,
            blocker,
            node("running", "running", "implement"),
        ]});
        let (status, created) = request(&app, Method::POST, "/campaigns", Some(input), true).await;
        assert_eq!(status, StatusCode::CREATED);

        let path = "/campaigns?view=digest&limit=1";
        let get_page = |etag: Option<HeaderValue>| {
            let app = app.clone();
            async move {
                let mut req = Request::builder()
                    .uri(path)
                    .header(header::AUTHORIZATION, "Bearer campaign-test-token");
                if let Some(etag) = etag {
                    req = req.header(header::IF_NONE_MATCH, etag);
                }
                app.oneshot(req.body(Body::empty()).unwrap()).await.unwrap()
            }
        };
        let response = get_page(None).await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "authenticated digest GET"
        );
        let etag = response.headers()[header::ETAG].clone();
        let bytes = to_bytes(response.into_body(), 1_000_000).await.unwrap();
        let page: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(page["limit"], 1);
        assert_eq!(page["offset"], 0);
        assert!(page.get("live").is_none());
        assert!(page.get("issue_drift").is_none());
        let listed = page["campaigns"].as_array().unwrap();
        assert_eq!(listed.len(), 1);
        let digest = &listed[0];
        for field in [
            "id",
            "title",
            "status",
            "auto_queue",
            "revision",
            "round",
            "updated_at",
        ] {
            assert_eq!(digest[field], created["campaign"][field], "{field}");
        }
        assert_eq!(digest["nodes_partial"], true);
        assert!(digest.get("nodes").is_none());
        assert_eq!(digest["node_total"], 7);
        assert_eq!(
            digest["node_counts"],
            json!({"pending": 1, "running": 2, "blocked": 1,
            "completed": 1, "failed": 1, "skipped": 1})
        );
        let approvals = digest["pending_approvals"].as_array().unwrap();
        assert_eq!(
            approvals
                .iter()
                .map(|node| node["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["current", "next-action", "blocker"]
        );
        assert_eq!(
            approvals[0],
            json!({"id": "current", "title": "Ready for landing",
            "assignee": "worker", "issue_url": "https://github.com/example/project/issues/42",
            "updated_at": created["campaign"]["nodes"][0]["updated_at"]})
        );

        assert_eq!(
            get_page(Some(etag)).await.status(),
            StatusCode::NOT_MODIFIED
        );
        let (status, second) = request(
            &app,
            Method::GET,
            "/campaigns?view=digest&limit=1&offset=1",
            None,
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(second["offset"], 1);
        assert_eq!(second["campaigns"][0]["id"], "older");
        assert_eq!(second["campaigns"][0]["pending_approvals"], json!([]));
        assert_eq!(second["campaigns"][0]["node_counts"]["completed"], 0);

        let mut resave = digest.clone();
        resave["expected_revision"] = digest["revision"].clone();
        let (status, _) = request(&app, Method::PUT, "/campaigns/digest", Some(resave), true).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, full) = request(&app, Method::GET, "/campaigns/digest", None, true).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(full["campaign"], created["campaign"]);
        pool.close().await;
        fixture.drop().await;
    }
}
