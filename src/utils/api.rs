use axum::{Json, http::StatusCode};
use serde_json::{Value, json};
use std::fmt::Display;

pub use super::api_limits::clamp_api_limit;

pub(crate) type ApiJsonResponse = (StatusCode, Json<Value>);

pub(crate) fn error_response(status: StatusCode, error: impl Display) -> ApiJsonResponse {
    (status, Json(json!({ "error": error.to_string() })))
}

pub fn bad_request(error: impl Display) -> ApiJsonResponse {
    error_response(StatusCode::BAD_REQUEST, error)
}

/// Maps the health server's status line back to a `StatusCode`; unknown lines become 500.
pub fn parse_health_status_code(status: &str) -> StatusCode {
    match status {
        "200 OK" => StatusCode::OK,
        "400 Bad Request" => StatusCode::BAD_REQUEST,
        "403 Forbidden" => StatusCode::FORBIDDEN,
        "404 Not Found" => StatusCode::NOT_FOUND,
        "422 Unprocessable Entity" => StatusCode::UNPROCESSABLE_ENTITY,
        "500 Internal Server Error" => StatusCode::INTERNAL_SERVER_ERROR,
        "502 Bad Gateway" => StatusCode::BAD_GATEWAY,
        "503 Service Unavailable" => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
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
        for (line, code) in [
            ("200 OK", 200),
            ("400 Bad Request", 400),
            ("403 Forbidden", 403),
            ("404 Not Found", 404),
            ("422 Unprocessable Entity", 422),
            ("500 Internal Server Error", 500),
            ("502 Bad Gateway", 502),
            ("503 Service Unavailable", 503),
        ] {
            assert_eq!(parse_health_status_code(line).as_u16(), code, "{line}");
        }
        for line in ["404 Missing", "200", "503 Unavailable", ""] {
            assert_eq!(
                parse_health_status_code(line),
                StatusCode::INTERNAL_SERVER_ERROR
            );
        }
        for src in [
            include_str!("../cli/direct.rs"),
            include_str!("../services/discord/agent_handoff.rs"),
            include_str!("../services/discord/agent_handoff/announce.rs"),
        ] {
            assert!(!src.contains("fn parse_health_status_code"));
        }
        for caller in [
            include_str!("../cli/direct.rs"),
            include_str!("../services/discord/agent_handoff/announce.rs"),
        ] {
            assert!(caller.contains("crate::utils::api::parse_health_status_code(status)"));
        }
    }
}
