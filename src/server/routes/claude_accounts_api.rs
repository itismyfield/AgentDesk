use axum::{Json, extract::State, http::StatusCode};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::server::ClaudeRateLimitRefreshOutcome;
use crate::services::cswap::{
    ClaudeAccount, ClaudeAccountUsage, ClaudeAccountUsageWindow, ClaudeAccountsResponse,
    CswapError, CswapService, CswapSwitchResult,
};

use super::AppState;

#[derive(Debug, Deserialize)]
pub struct SwitchClaudeAccountRequest {
    pub account: String,
}

/// GET /api/claude-accounts — local cswap account usage + active account.
pub async fn get_claude_accounts(State(state): State<AppState>) -> (StatusCode, Json<Value>) {
    let hostname = crate::services::platform::hostname_short();
    let instance_id = state.cluster_instance_id.clone();
    let service = CswapService::global();

    let result = service
        .list_accounts(hostname.clone(), instance_id.clone())
        .await;
    list_response(result, hostname, instance_id)
}

pub(super) fn list_response(
    result: Result<ClaudeAccountsResponse, CswapError>,
    hostname: String,
    instance_id: Option<String>,
) -> (StatusCode, Json<Value>) {
    match result {
        Ok(response) => (StatusCode::OK, Json(public_list(response))),
        Err(error) => error_response(&error, hostname, instance_id),
    }
}

fn public_list(response: ClaudeAccountsResponse) -> Value {
    let accounts: Vec<_> = response.accounts.iter().map(public_account).collect();
    let mut body = json!({
        "schemaVersion": response.schema_version,
        "status": response.status,
        "hostname": response.hostname,
        "fetchedAt": response.fetched_at,
        "servedAt": response.served_at,
        "cacheTtlSeconds": response.cache_ttl_seconds,
        "usageDataStale": response.usage_data_stale,
        "activeAccountNumber": response.active_account_number,
        "accounts": accounts,
    });
    if let Some(instance_id) = response.instance_id {
        body["instanceId"] = json!(instance_id);
    }
    if response.usage_data_stale {
        body["staleReason"] = json!("cswap usage refresh failed");
    }
    body
}

fn valid_timestamp(raw: Option<&str>) -> Option<&str> {
    raw.filter(|value| DateTime::parse_from_rfc3339(value).is_ok())
}

fn public_account(account: &ClaudeAccount) -> Value {
    let label = account
        .number
        .map_or_else(|| "Claude account".to_owned(), |n| format!("#{n}"));
    let usage_status = match account.usage_status.as_deref() {
        Some("ok") => Some("ok"),
        Some(raw) => {
            let status = raw.to_ascii_lowercase();
            if status.contains("expir") || status.contains("auth") {
                Some("auth_expired")
            } else if ["err", "fail", "unavail", "rate"]
                .iter()
                .any(|part| status.contains(*part))
            {
                Some("unavailable")
            } else {
                None
            }
        }
        None => None,
    };
    json!({
        "number": account.number,
        "label": label,
        "active": account.active,
        "usageStatus": usage_status,
        "usage": account.usage.as_ref().map(public_usage),
        "usageFetchedAt": valid_timestamp(account.usage_fetched_at.as_deref()),
        "usageAgeSeconds": account.usage_age_seconds,
    })
}

fn public_window(pct: Option<f64>, resets_at: Option<&str>) -> Value {
    json!({"pct": pct, "resetsAt": valid_timestamp(resets_at)})
}

fn public_usage(usage: &ClaudeAccountUsage) -> Value {
    let window =
        |input: &ClaudeAccountUsageWindow| public_window(input.pct, input.resets_at.as_deref());
    let mut body = json!({
        "fiveHour": usage.five_hour.as_ref().map(window),
        "sevenDay": usage.seven_day.as_ref().map(window),
    });
    let scoped = usage.extra.get("scoped").and_then(Value::as_array);
    for (key, name) in [
        ("7d Fable", "Fable"),
        ("7d Opus", "Opus"),
        ("7d Sonnet", "Sonnet"),
    ] {
        let raw = usage
            .extra
            .get(key)
            .filter(|value| value.is_object())
            .or_else(|| scoped?.iter().find(|item| item["name"] == name));
        if let Some(raw) = raw {
            body[key] = public_window(raw["pct"].as_f64(), raw["resetsAt"].as_str());
        }
    }
    body
}

/// POST /api/claude-accounts/switch — switch this node's global Claude auth.
pub async fn switch_claude_account(
    State(state): State<AppState>,
    Json(body): Json<SwitchClaudeAccountRequest>,
) -> (StatusCode, Json<Value>) {
    let hostname = crate::services::platform::hostname_short();
    let instance_id = state.cluster_instance_id.clone();
    let service = CswapService::global();

    let requested_slot = body.account.trim().parse::<u64>().ok();
    let result = match service.switch_account(&body.account).await {
        Ok(result) => result,
        Err(error) => {
            let failed_at = Utc::now();
            tracing::warn!(
                target = "audit.claude_accounts",
                timestamp = %failed_at.to_rfc3339(),
                node = %hostname,
                instance_id = ?instance_id,
                requested_slot = ?requested_slot,
                code = error.code(),
                "Claude account switch failed via dashboard"
            );
            return error_response(&error, hostname, instance_id);
        }
    };

    let switched_at = Utc::now();
    tracing::info!(
        target = "audit.claude_accounts",
        timestamp = %switched_at.to_rfc3339(),
        node = %hostname,
        instance_id = ?instance_id,
        requested_slot = ?requested_slot,
        switched = result.switched,
        from_slot = ?switch_slot(result.from.as_ref()),
        to_slot = ?switch_slot(result.to.as_ref()),
        "Claude account switch requested via dashboard"
    );

    let rate_limit_refresh = state
        .pg_pool
        .clone()
        .map(crate::server::spawn_claude_rate_limit_refresh_if_leader);
    switch_response(
        result,
        hostname,
        instance_id,
        switched_at,
        rate_limit_refresh,
    )
}

pub(super) fn switch_response(
    result: CswapSwitchResult,
    hostname: String,
    instance_id: Option<String>,
    switched_at: DateTime<Utc>,
    rate_limit_refresh: Option<ClaudeRateLimitRefreshOutcome>,
) -> (StatusCode, Json<Value>) {
    let (triggered, dispatch_gate_refreshed, refreshed_at, reason) = rate_limit_refresh.map_or(
        (false, false, None, Some("postgres_pool_unavailable")),
        |refresh| {
            (
                refresh.triggered,
                refresh.dispatch_gate_refreshed,
                refresh.refreshed_at,
                refresh.reason,
            )
        },
    );
    (
        StatusCode::OK,
        Json(json!({
            "schemaVersion": 1,
            "status": "ok",
            "hostname": hostname,
            "instanceId": instance_id,
            "switchedAt": switched_at,
            "switched": result.switched,
            "from": switch_slot(result.from.as_ref()),
            "to": switch_slot(result.to.as_ref()),
            "rateLimitRefresh": {
                "triggered": triggered,
                "dispatchGateRefreshed": dispatch_gate_refreshed,
                "refreshedAt": refreshed_at,
                "reason": reason,
                "error": null,
            },
        })),
    )
}

fn switch_slot(value: Option<&Value>) -> Option<u64> {
    let value = value?;
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn error_response(
    error: &CswapError,
    hostname: String,
    instance_id: Option<String>,
) -> (StatusCode, Json<Value>) {
    let (http_status, status, message) = match error {
        CswapError::NotInstalled => (
            StatusCode::SERVICE_UNAVAILABLE,
            "not_installed",
            "cswap is not installed or is not executable",
        ),
        CswapError::SwitchInProgress => (
            StatusCode::CONFLICT,
            "switch_in_progress",
            "another Claude account switch is already in progress",
        ),
        CswapError::Timeout { .. } => (
            StatusCode::GATEWAY_TIMEOUT,
            "execution_failure",
            "cswap timed out",
        ),
        CswapError::AccountRequired => (
            StatusCode::BAD_REQUEST,
            "bad_request",
            "account is required",
        ),
        CswapError::CommandFailed { .. }
        | CswapError::Exec(_)
        | CswapError::InvalidUtf8(_)
        | CswapError::Json(_) => (
            StatusCode::BAD_GATEWAY,
            "execution_failure",
            "cswap could not complete the request",
        ),
    };
    (
        http_status,
        Json(json!({
            "schemaVersion": 1,
            "status": status,
            "code": error.code(),
            "hostname": hostname,
            "instanceId": instance_id,
            "fetchedAt": Utc::now(),
            "error": message,
            "install": {
                "command": "uv tool install claude-swap",
                "binaryHint": "~/.local/bin/cswap"
            }
        })),
    )
}
