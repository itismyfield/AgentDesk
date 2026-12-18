use axum::http::StatusCode;

/// Maps the health server's status line back to a `StatusCode`; unknown lines become 500.
pub fn parse_health_status_code(status: &str) -> StatusCode {
    match status {
        "200 OK" => StatusCode::OK,
        "400 Bad Request" => StatusCode::BAD_REQUEST,
        "403 Forbidden" => StatusCode::FORBIDDEN,
        "404 Not Found" => StatusCode::NOT_FOUND,
        "409 Conflict" => StatusCode::CONFLICT,
        "422 Unprocessable Entity" => StatusCode::UNPROCESSABLE_ENTITY,
        "500 Internal Server Error" => StatusCode::INTERNAL_SERVER_ERROR,
        "502 Bad Gateway" => StatusCode::BAD_GATEWAY,
        "503 Service Unavailable" => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}
