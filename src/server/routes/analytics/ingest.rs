use axum::{
    Json,
    extract::{FromRequest, Request, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;

use crate::api_caller_observability::{AuthStrength, RequestPrincipal};
use crate::app_state::AppState;
use crate::error::{AppError, ErrorCode};
use crate::services::provider_auth_profile::validate_profile_id;

const MAX_AGE_MILLIS: i64 = 1_800_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    provider: String,
    profile_id: String,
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
        if self.profile_id != "default" && validate_profile_id(&self.profile_id).is_err() {
            return Err(AppError::bad_request("invalid usage profile"));
        }
        if !fresh(self.observed_at_millis, now) {
            return Err(AppError::bad_request("usage observation is not fresh"));
        }
        if self.available == Some(false) {
            if self.captured_at_millis.is_some() || self.windows.is_some() {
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
        for window in windows {
            let name = match (self.provider.as_str(), window.key.as_str()) {
                (_, "session") => "5h",
                (_, "weekly") => "7d",
                ("claude", "weekly_opus") => "7d Opus",
                ("claude", "weekly_fable") => "7d Fable",
                _ => return Err(AppError::bad_request("unsupported usage window")),
            };
            if !seen.insert(name)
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
            measured |= window.remaining_pct.is_some();
            let utilization = window.remaining_pct.map(|pct| {
                if pct > 0.0 {
                    (100.0 - pct).min(100.0f64.next_down())
                } else {
                    100.0
                }
            });
            let used = utilization.map(|pct| {
                if self.provider == "codex" {
                    pct.round() as i64
                } else {
                    pct.floor() as i64
                }
            });
            let remaining = used.map(|used| {
                if used == 100 && window.remaining_pct.is_some_and(|pct| pct > 0.0) {
                    1
                } else {
                    100 - used
                }
            });
            buckets.push(json!({
                "name": name,
                "key": window.key,
                "limit": 100,
                "used": used,
                "remaining": remaining,
                "utilization": utilization,
                "remaining_pct": window.remaining_pct,
                "reset": window.resets_at_millis.map(|ms| ms / 1000),
                "resets_at_millis": window.resets_at_millis
            }));
        }
        if !measured {
            return Err(AppError::bad_request(
                "at least one measured usage window is required",
            ));
        }
        buckets.sort_by(|left, right| left["key"].as_str().cmp(&right["key"].as_str()));
        Ok(Some(json!({ "buckets": buckets })))
    }
}

fn fresh(stamp: i64, now: i64) -> bool {
    stamp > 0
        && now
            .checked_sub(stamp)
            .is_some_and(|age| (0..MAX_AGE_MILLIS).contains(&age))
}

pub(in crate::server::routes) async fn ingest(
    State(state): State<AppState<crate::services::discord::health::HealthRegistry>>,
    req: Request,
) -> Result<StatusCode, AppError> {
    if !req
        .extensions()
        .get::<RequestPrincipal>()
        .is_some_and(|principal| principal.auth_strength == AuthStrength::ServerAdmin)
    {
        return Err(AppError::new(
            StatusCode::UNAUTHORIZED,
            ErrorCode::Policy,
            "usage ingest requires the server bearer token",
        ));
    }

    let Json(snapshot) = Json::<Snapshot>::from_request(req, &state)
        .await
        .map_err(|error| {
            AppError::new(
                error.status(),
                ErrorCode::Validation,
                "invalid usage snapshot body",
            )
        })?;
    let now = chrono::Utc::now().timestamp_millis();
    let data = snapshot.validated_payload(now)?;
    let pool = state.pg_pool_ref().ok_or_else(|| {
        AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Database,
            "postgres pool unavailable",
        )
    })?;
    let result = sqlx::query(
        "INSERT INTO rate_limit_cache_external
           (provider, profile_id, data, captured_at_millis, observed_at_millis, available)
         VALUES ($1, $2, $3, $4, $5, $3 IS NOT NULL)
         ON CONFLICT (provider, profile_id)
         DO UPDATE SET data = COALESCE(EXCLUDED.data, rate_limit_cache_external.data),
                       captured_at_millis = COALESCE(EXCLUDED.captured_at_millis, rate_limit_cache_external.captured_at_millis),
                       observed_at_millis = EXCLUDED.observed_at_millis,
                       available = EXCLUDED.available
         WHERE EXCLUDED.observed_at_millis > rate_limit_cache_external.observed_at_millis
           AND (NOT EXCLUDED.available OR rate_limit_cache_external.captured_at_millis IS NULL
                OR EXCLUDED.captured_at_millis > rate_limit_cache_external.captured_at_millis
                OR (EXCLUDED.captured_at_millis = rate_limit_cache_external.captured_at_millis
                    AND EXCLUDED.data = rate_limit_cache_external.data))",
    )
    .bind(&snapshot.provider)
    .bind(&snapshot.profile_id)
    .bind(data)
    .bind(snapshot.captured_at_millis)
    .bind(snapshot.observed_at_millis)
    .execute(pool)
    .await
    .map_err(|_| AppError::new(StatusCode::SERVICE_UNAVAILABLE, ErrorCode::Database, "usage snapshot was not stored"))?;
    if result.rows_affected() != 0 {
        crate::services::provider_usage::snapshots::refresh_provider_pressure_from_db(pool).await;
    }
    Ok(StatusCode::NO_CONTENT)
}
