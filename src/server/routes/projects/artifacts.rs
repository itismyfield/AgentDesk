use std::io::Write;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tower_http::services::ServeFile;

use super::{Author, Scope, Site, error};
use crate::db::projects::{artifacts, conflict, invalid, missing};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::cluster::session_routing::worker_api_base_url_from_capabilities;

const LIMIT_BYTES: usize = 1024 * 1024 * 1024;

#[derive(Deserialize)]
pub struct Named {
    name: String,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProjectArtifactResponse {
    artifact: artifacts::Stored,
}

fn root() -> AppResult<std::path::PathBuf> {
    let root = crate::config::runtime_root();
    let root = root.ok_or_else(|| AppError::internal("runtime root is not configured"))?;
    Ok(root.join("artifacts"))
}

pub async fn put(
    State(site): State<Site>,
    scope: Scope,
    Author(..): Author,
    Query(named): Query<Named>,
    headers: HeaderMap,
    body: Body,
) -> AppResult<Json<ProjectArtifactResponse>> {
    let media = headers.get(header::CONTENT_TYPE);
    let media = media.and_then(|value| value.to_str().ok());
    let (Some(media), false) = (media, named.name.trim().is_empty()) else {
        return Err(error(invalid(
            "artifact_invalid",
            "이름과 Content-Type을 적으세요.",
        )));
    };
    let node = site.node.clone();
    let dir = root()?;
    std::fs::create_dir_all(&dir)?;
    let mut file = tempfile::NamedTempFile::new_in(&dir)?;
    let mut hash = Sha256::new();
    let mut bytes = 0;
    let mut chunks = body.into_data_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|error| AppError::bad_request(error.to_string()))?;
        bytes += chunk.len();
        if bytes > LIMIT_BYTES {
            let status = StatusCode::PAYLOAD_TOO_LARGE;
            let refused = AppError::new(status, ErrorCode::Validation, "산출물이 너무 큽니다.");
            return Err(refused.with_context("limit_bytes", LIMIT_BYTES));
        }
        hash.update(&chunk);
        file = tokio::task::spawn_blocking(move || file.write_all(&chunk).map(|()| file))
            .await
            .map_err(|error| AppError::internal(error.to_string()))??;
    }
    let hash = hex::encode(hash.finalize());
    file.as_file().sync_all()?;
    let kept = file.persist(dir.join(&hash));
    kept.map_err(|error| AppError::from(error.error))?;
    let new = artifacts::Stored {
        hash: format!("sha256:{hash}"),
        node_id: node,
        bytes: bytes as i64,
        media_type: media.to_owned(),
        name: named.name,
    };
    let artifact = artifacts::put(&scope.pool, &new).await.map_err(error)?;
    Ok(Json(ProjectArtifactResponse { artifact }))
}

pub async fn get(
    State(site): State<Site>,
    scope: Scope,
    Path(hash): Path<String>,
    request: Request,
) -> AppResult<Response> {
    let stored = artifacts::get(&scope.pool, &hash).await.map_err(error)?;
    let stored = stored.ok_or_else(|| error(missing("artifact", &hash)))?;
    if site.node != stored.node_id {
        let row =
            sqlx::query_scalar("SELECT capabilities FROM worker_nodes WHERE instance_id = $1");
        let row: Option<Value> = row
            .bind(&stored.node_id)
            .fetch_optional(&scope.pool)
            .await
            .map_err(error)?;
        let base = row.as_ref().and_then(worker_api_base_url_from_capabilities);
        let base = base.ok_or_else(|| {
            let refused = conflict(
                "artifact_node_unknown",
                "산출물을 가진 노드의 주소를 모릅니다.",
            );
            error(refused.with_context("node", &stored.node_id))
        })?;
        let url = format!(
            "{}/api/project-artifacts/{hash}",
            base.trim_end_matches('/')
        );
        return Ok(Redirect::temporary(&url).into_response());
    }
    let path = root()?.join(hash.trim_start_matches("sha256:"));
    let served = ServeFile::new(path).try_call(request).await?;
    let mut response = served.map(Body::new);
    if response.status() == StatusCode::NOT_FOUND {
        return Err(error(missing("artifact", &hash)));
    }
    let headers = response.headers_mut();
    let media = HeaderValue::from_str(&stored.media_type);
    let media = media.unwrap_or(HeaderValue::from_static("application/octet-stream"));
    headers.insert(header::CONTENT_TYPE, media);
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment"),
    );
    Ok(response)
}
