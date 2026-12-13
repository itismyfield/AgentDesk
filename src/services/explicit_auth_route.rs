//! Explicit-auth mutation labels shared by the boot audit and handler gates.
//! Kept in services so auto-queue handlers do not depend on the HTTP layer.

use axum::Json;
use axum::http::{HeaderMap, StatusCode};
use serde_json::json;

use crate::services::agents::request_identity::trimmed_header_value;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ExplicitAuthMutationRoute {
    /// Domain shown in the boot audit.
    pub domain: &'static str,
    /// Existing operation label echoed in the guard's 401 response.
    pub operation: &'static str,
}

impl ExplicitAuthMutationRoute {
    const fn new(domain: &'static str, operation: &'static str) -> Self {
        Self { domain, operation }
    }

    pub const KANBAN_REREVIEW: Self = Self::new("kanban", "rereview");
    pub const KANBAN_BATCH_REREVIEW: Self = Self::new("kanban", "batch rereview");
    pub const KANBAN_REOPEN: Self = Self::new("kanban", "reopen");
    pub const KANBAN_FORCE_TRANSITION: Self = Self::new("kanban", "force-transition");
    pub const AUTO_QUEUE_SUBMIT_ORDER: Self = Self::new("auto-queue", "submit_order");

    /// Preserve the existing token/channel policy while sharing the operation
    /// label with the audit. The explicit guard does not accept Origin/Referer.
    pub fn require(
        self,
        headers: &axum::http::HeaderMap,
    ) -> Result<(), (axum::http::StatusCode, axum::Json<serde_json::Value>)> {
        require_explicit_bearer_token(headers, self.operation)
    }
}

impl std::fmt::Debug for ExplicitAuthMutationRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Preserve the legacy quoted "domain: operation" audit log format.
        write!(f, "\"{}: {}\"", self.domain, self.operation)
    }
}

pub(crate) fn require_explicit_bearer_token(
    headers: &HeaderMap,
    operation: &str,
) -> Result<(), (StatusCode, Json<serde_json::Value>)> {
    let config = crate::config::runtime_config();
    if let Some(expected_token) = config.server.auth_token.as_deref() {
        if !expected_token.is_empty() {
            let provided = trimmed_header_value(headers, "authorization")
                .and_then(|value| value.strip_prefix("Bearer "))
                .map(str::trim);
            if !provided
                .map(|token| crate::utils::auth::constant_time_token_eq(expected_token, token))
                .unwrap_or(false)
            {
                return Err((
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"error": format!("{operation} requires explicit Bearer token")})),
                ));
            }
        }
    }

    if let Some(expected_channel_id) = config
        .kanban
        .manager_channel_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let provided_channel_id = trimmed_header_value(headers, "x-channel-id");
        if provided_channel_id != Some(expected_channel_id) {
            return Err((
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": format!("{operation} requires PMD channel authorization")})),
            ));
        }
    }

    Ok(())
}
