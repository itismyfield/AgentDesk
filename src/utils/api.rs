// audit-allow: limit_clamp_helper_definition — this module owns the shared
// `clamp_api_limit` / `clamp_limit` helpers, so the inline `clamp(1, ...)`
// call below is the single canonical site for the API-limit shape (#1698).
pub(crate) fn clamp_limit(limit: Option<usize>, default: usize, max: usize) -> usize {
    limit.unwrap_or(default).clamp(1, max)
}

pub fn clamp_api_limit(limit: Option<usize>) -> usize {
    clamp_limit(limit, 50, 2_000)
}

use axum::{Json, http::StatusCode};
use serde_json::{Value, json};
use std::fmt::Display;

pub(crate) type ApiJsonResponse = (StatusCode, Json<Value>);

pub(crate) fn error_response(status: StatusCode, error: impl Display) -> ApiJsonResponse {
    (status, Json(json!({ "error": error.to_string() })))
}

pub fn bad_request(error: impl Display) -> ApiJsonResponse {
    error_response(StatusCode::BAD_REQUEST, error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_api_limit_defaults_and_bounds() {
        assert_eq!(clamp_api_limit(None), 50);
        assert_eq!(clamp_api_limit(Some(0)), 1);
        assert_eq!(clamp_api_limit(Some(12)), 12);
        assert_eq!(clamp_api_limit(Some(250)), 250);
        assert_eq!(clamp_api_limit(Some(750)), 750);
        assert_eq!(clamp_api_limit(Some(2_500)), 2_000);
    }

    #[test]
    fn error_helpers_preserve_simple_error_shape() {
        let (status, Json(body)) =
            error_response(StatusCode::INTERNAL_SERVER_ERROR, "database unavailable");

        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body, json!({ "error": "database unavailable" }));
    }

    #[test]
    fn health_status_code_has_one_mapping() {
        use crate::utils::http_status::parse_health_status_code;
        for (line, code) in [
            ("200 OK", StatusCode::OK),
            ("400 Bad Request", StatusCode::BAD_REQUEST),
            ("403 Forbidden", StatusCode::FORBIDDEN),
            ("404 Not Found", StatusCode::NOT_FOUND),
            ("409 Conflict", StatusCode::CONFLICT),
            ("422 Unprocessable Entity", StatusCode::UNPROCESSABLE_ENTITY),
            (
                "500 Internal Server Error",
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            ("502 Bad Gateway", StatusCode::BAD_GATEWAY),
            ("503 Service Unavailable", StatusCode::SERVICE_UNAVAILABLE),
        ] {
            assert_eq!(parse_health_status_code(line), code, "{line}");
        }
        for line in ["404 Missing", "200", "503 Unavailable", ""] {
            assert_eq!(
                parse_health_status_code(line),
                StatusCode::INTERNAL_SERVER_ERROR,
                "{line}"
            );
        }
    }
}
