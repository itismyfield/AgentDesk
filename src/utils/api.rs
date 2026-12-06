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
}
