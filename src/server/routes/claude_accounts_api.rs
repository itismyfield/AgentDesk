use axum::{Json, extract::State, http::StatusCode, response::IntoResponse};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::server::ClaudeRateLimitRefreshOutcome;

use crate::services::cswap::{
    ClaudeAccount, ClaudeAccountUsage, ClaudeAccountUsageWindow, ClaudeAccountsResponse,
    ClaudeAccountsStatus, CswapError, CswapService, CswapSwitchResult,
};

use super::AppState;

#[derive(Debug, Deserialize)]
pub struct SwitchClaudeAccountRequest {
    pub account: String,
}

/// GET /api/claude-accounts — local cswap account usage + active account.
pub async fn get_claude_accounts(State(state): State<AppState>) -> impl IntoResponse {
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
) -> (StatusCode, Json<ClaudeAccountsGetResponse>) {
    match result {
        Ok(response) => (
            StatusCode::OK,
            Json(ClaudeAccountsGetResponse::List(AccountList {
                schema_version: response.schema_version,
                status: response.status,
                hostname: response.hostname,
                instance_id: response.instance_id,
                fetched_at: response.fetched_at,
                served_at: response.served_at,
                cache_ttl_seconds: response.cache_ttl_seconds,
                usage_data_stale: response.usage_data_stale,
                stale_code: response.usage_data_stale.then_some("refresh_failed"),
                stale_reason: response
                    .usage_data_stale
                    .then_some("Claude usage refresh failed"),
                active_account_number: response.active_account_number,
                accounts: response.accounts.iter().map(AccountView::from).collect(),
            })),
        ),
        Err(error) => (
            status_for_error(&error),
            Json(ClaudeAccountsGetResponse::Failure(AccountListFailure {
                schema_version: 1,
                status: error_status(&error),
                code: error.code(),
                hostname,
                instance_id,
                fetched_at: Utc::now(),
                error: match error {
                    CswapError::NotInstalled => "cswap is not installed or is not executable",
                    CswapError::Timeout { .. } => "Claude account lookup timed out",
                    _ => "Claude account lookup failed",
                },
                install: InstallHint {
                    command: "uv tool install claude-swap",
                    binary_hint: "~/.local/bin/cswap",
                },
            })),
        ),
    }
}

#[derive(Serialize)]
#[serde(untagged)]
pub(super) enum ClaudeAccountsGetResponse {
    List(AccountList),
    Failure(AccountListFailure),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AccountList {
    schema_version: u64,
    status: ClaudeAccountsStatus,
    hostname: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    instance_id: Option<String>,
    fetched_at: DateTime<Utc>,
    served_at: DateTime<Utc>,
    cache_ttl_seconds: u64,
    usage_data_stale: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    stale_code: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stale_reason: Option<&'static str>,
    active_account_number: Option<u64>,
    accounts: Vec<AccountView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AccountListFailure {
    schema_version: u64,
    status: &'static str,
    code: &'static str,
    hostname: String,
    instance_id: Option<String>,
    fetched_at: DateTime<Utc>,
    error: &'static str,
    install: InstallHint,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InstallHint {
    command: &'static str,
    binary_hint: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AccountView {
    number: Option<u64>,
    label: String,
    active: bool,
    usage_status: Option<&'static str>,
    usage: Option<UsageView>,
    usage_fetched_at: Option<DateTime<chrono::FixedOffset>>,
    usage_age_seconds: Option<f64>,
}

impl From<&ClaudeAccount> for AccountView {
    fn from(account: &ClaudeAccount) -> Self {
        Self {
            number: account.number,
            label: account
                .number
                .map_or_else(|| "Claude account".to_owned(), |n| format!("#{n}")),
            active: account.active,
            usage_status: match account.usage_status.as_deref() {
                Some("ok") => Some("ok"),
                Some("token_expired" | "auth_expired" | "expired") => Some("token_expired"),
                Some("relogin_required") => Some("relogin_required"),
                Some("keychain_unavailable" | "unavailable" | "error" | "rate_limited") => {
                    Some("unavailable")
                }
                Some("api_key") => Some("api_key"),
                Some("no_credentials") => Some("no_credentials"),
                Some("foreign_credential") => Some("foreign_credential"),
                _ => None,
            },
            usage: account.usage.as_ref().map(UsageView::from),
            usage_fetched_at: account
                .usage_fetched_at
                .as_deref()
                .and_then(valid_timestamp),
            usage_age_seconds: account.usage_age_seconds,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UsageView {
    pub(super) five_hour: Option<UsageWindowView>,
    pub(super) seven_day: Option<UsageWindowView>,
    #[serde(rename = "7d Fable", skip_serializing_if = "Option::is_none")]
    pub(super) fable: Option<UsageWindowView>,
    #[serde(rename = "7d Opus", skip_serializing_if = "Option::is_none")]
    opus: Option<UsageWindowView>,
    #[serde(rename = "7d Sonnet", skip_serializing_if = "Option::is_none")]
    sonnet: Option<UsageWindowView>,
}

impl From<&ClaudeAccountUsage> for UsageView {
    fn from(usage: &ClaudeAccountUsage) -> Self {
        Self {
            five_hour: usage.five_hour.as_ref().map(UsageWindowView::from),
            seven_day: usage.seven_day.as_ref().map(UsageWindowView::from),
            fable: model_window(usage, "7d Fable", "Fable"),
            opus: model_window(usage, "7d Opus", "Opus"),
            sonnet: model_window(usage, "7d Sonnet", "Sonnet"),
        }
    }
}

fn model_window(usage: &ClaudeAccountUsage, key: &str, model: &str) -> Option<UsageWindowView> {
    let window = usage
        .extra
        .get(key)
        .filter(|value| value.is_object())
        .or_else(|| {
            usage
                .extra
                .get("scoped")?
                .as_array()?
                .iter()
                .find(|window| window["name"] == model)
        })?;
    Some(UsageWindowView {
        pct: window["pct"].as_f64(),
        resets_at: window["resetsAt"].as_str().and_then(valid_timestamp),
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UsageWindowView {
    pub(super) pct: Option<f64>,
    pub(super) resets_at: Option<DateTime<chrono::FixedOffset>>,
}

impl From<&ClaudeAccountUsageWindow> for UsageWindowView {
    fn from(window: &ClaudeAccountUsageWindow) -> Self {
        Self {
            pct: window.pct,
            resets_at: window.resets_at.as_deref().and_then(valid_timestamp),
        }
    }
}

fn valid_timestamp(raw: &str) -> Option<DateTime<chrono::FixedOffset>> {
    DateTime::parse_from_rfc3339(raw).ok()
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
    if result.switched
        && crate::server::rate_limit_profiles::invalidate_usage_binding(
            state.pg_pool_ref(),
            "claude",
            "default",
        )
        .await
        .is_err()
    {
        tracing::warn!("[rate-limit-sync] Claude default quota binding invalidation failed");
    }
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

fn status_for_error(error: &CswapError) -> StatusCode {
    match error {
        CswapError::NotInstalled => StatusCode::SERVICE_UNAVAILABLE,
        CswapError::Timeout { .. } => StatusCode::GATEWAY_TIMEOUT,
        CswapError::AccountRequired => StatusCode::BAD_REQUEST,
        CswapError::SwitchInProgress => StatusCode::CONFLICT,
        CswapError::CommandFailed { .. }
        | CswapError::Exec(_)
        | CswapError::InvalidUtf8(_)
        | CswapError::Json(_) => StatusCode::BAD_GATEWAY,
    }
}

fn error_status(error: &CswapError) -> &'static str {
    match error {
        CswapError::NotInstalled => "not_installed",
        CswapError::SwitchInProgress => "switch_in_progress",
        CswapError::Timeout { .. }
        | CswapError::CommandFailed { .. }
        | CswapError::Exec(_)
        | CswapError::InvalidUtf8(_)
        | CswapError::Json(_) => "execution_failure",
        CswapError::AccountRequired => "bad_request",
    }
}
