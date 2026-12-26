use axum::{
    Json,
    extract::{FromRequest, Request, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;

use crate::api_caller_observability::{AuthStrength, RequestPrincipal};
use crate::error::{AppError, ErrorCode};
use crate::services::provider_auth_profile::validate_profile_id;

const MAX_FUTURE_SKEW_MILLIS: i64 = 30_000;
const MAX_AGE_MILLIS: i64 = 1_800_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    provider: String,
    profile_id: String,
    source_profile_id: Option<String>,
    observed_at_millis: i64,
    available: Option<bool>,
    captured_at_millis: Option<i64>,
    windows: Option<Vec<Window>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Window {
    key: String,
    remaining_pct: Option<f64>,
    resets_at_millis: Option<i64>,
}

impl Snapshot {
    fn validated_payload(&self, now: i64) -> Result<Option<Value>, AppError> {
        if !matches!(self.provider.as_str(), "claude" | "codex") {
            return Err(AppError::bad_request("unsupported usage provider"));
        }
        if (self.profile_id != "default" && validate_profile_id(&self.profile_id).is_err())
            || self
                .source_profile_id
                .as_deref()
                .is_some_and(|id| validate_profile_id(id).is_err())
        {
            return Err(AppError::bad_request("invalid usage profile"));
        }
        if !fresh(self.observed_at_millis, now) {
            return Err(AppError::bad_request("usage observation is not fresh"));
        }
        if self.available == Some(false) {
            if self.captured_at_millis.is_some()
                || self.windows.is_some()
                || self.source_profile_id.is_some()
            {
                return Err(AppError::bad_request(
                    "unavailable usage cannot include a snapshot",
                ));
            }
            return Ok(None);
        }

        let (Some(captured), Some(windows)) = (self.captured_at_millis, &self.windows) else {
            return Err(AppError::bad_request("usage snapshot fields are required"));
        };
        if !fresh(captured, now) || captured > self.observed_at_millis {
            return Err(AppError::bad_request("usage snapshot is not fresh"));
        }

        let mut seen = HashSet::new();
        let mut buckets = Vec::new();
        let mut measured = false;
        let fable = windows
            .iter()
            .filter(|w| matches!(w.key.as_str(), "weekly_opus" | "weekly_fable"))
            .max_by_key(|w| (w.remaining_pct.is_some(), w.key == "weekly_fable"));
        for window in windows {
            let name = match (self.provider.as_str(), window.key.as_str()) {
                (_, "session") => "5h",
                (_, "weekly") => "7d",
                ("claude", "weekly_opus" | "weekly_fable") => "7d Fable",
                _ => return Err(AppError::bad_request("unsupported usage window")),
            };
            if !seen.insert(window.key.as_str())
                || window
                    .remaining_pct
                    .is_some_and(|pct| !(0.0..=100.0).contains(&pct))
                || window.resets_at_millis.is_some_and(|stamp| {
                    stamp <= 0
                        || chrono::DateTime::from_timestamp_millis(stamp).is_none()
                        || (window.remaining_pct.is_some() && stamp <= captured)
                })
            {
                return Err(AppError::bad_request("invalid or duplicate usage window"));
            }
            if name == "7d Fable" && fable.is_some_and(|winner| winner.key != window.key) {
                continue;
            }
            let mut bucket = json!({
                "name": name,
                "key": if name == "7d Fable" { "weekly_fable" } else { window.key.as_str() },
                "limit": 100,
                "used": null,
                "remaining": null,
                "remaining_pct": window.remaining_pct,
                "reset": window.resets_at_millis.map(|ms| ms / 1000),
                "resets_at_millis": window.resets_at_millis
            });
            if let Some(remaining) = window.remaining_pct {
                measured = true;
                let utilization = if remaining == 0.0 {
                    100.0
                } else {
                    (100.0 - remaining).min(100.0f64.next_down())
                };
                let used = if self.provider == "codex" {
                    utilization.round()
                } else {
                    utilization.floor()
                } as i64;
                bucket["utilization"] = json!(utilization);
                bucket["used"] = json!(used);
                bucket["remaining"] = json!((100 - used).max(i64::from(remaining > 0.0)));
            }
            buckets.push(bucket);
        }
        if !measured {
            return Err(AppError::bad_request(
                "at least one measured usage window is required",
            ));
        }
        buckets.sort_by(|left, right| left["key"].as_str().cmp(&right["key"].as_str()));
        let mut data = json!({ "buckets": buckets });
        if let Some(source) = &self.source_profile_id {
            data["source_profile_id"] = json!(source);
        }
        Ok(Some(data))
    }
}

fn fresh(stamp: i64, now: i64) -> bool {
    stamp > 0 && (-MAX_FUTURE_SKEW_MILLIS..MAX_AGE_MILLIS).contains(&now.saturating_sub(stamp))
}

pub(in crate::server::routes) async fn ingest(
    State(pool): State<Option<sqlx::PgPool>>,
    req: Request,
) -> Result<StatusCode, AppError> {
    if !req
        .extensions()
        .get::<RequestPrincipal>()
        .is_some_and(|principal| {
            matches!(
                principal.auth_strength,
                AuthStrength::Loopback | AuthStrength::ServerAdmin
            )
        })
    {
        return Err(AppError::new(
            StatusCode::UNAUTHORIZED,
            ErrorCode::Policy,
            "usage ingest requires a direct loopback request or the server bearer token",
        ));
    }

    let Json(snapshot) = Json::<Snapshot>::from_request(req, &())
        .await
        .map_err(|error| {
            AppError::new(
                error.status(),
                ErrorCode::Validation,
                "invalid usage snapshot body",
            )
        })?;
    let data = snapshot.validated_payload(chrono::Utc::now().timestamp_millis())?;
    let pool = super::super::respond::require_db_pool(pool.as_ref())?;
    let stored = super::analytics_service::api_usage::store_external_usage_pg(
        pool,
        &snapshot.provider,
        &snapshot.profile_id,
        data,
        snapshot.captured_at_millis,
        snapshot.observed_at_millis,
    )
    .await
    .map_err(|_| {
        AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Database,
            "usage snapshot was not stored",
        )
    })?;
    if stored {
        crate::services::provider_usage::snapshots::refresh_provider_pressure_from_db(pool).await;
    }
    Ok(StatusCode::NO_CONTENT)
}
