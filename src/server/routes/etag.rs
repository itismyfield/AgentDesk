//! Body ETags for JSON GETs, so a client already holding the body gets 304 instead of the payload.

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

/// Weak ETag shared across content encodings. Sorted serde_json object keys
/// keep equal values hashing equally.
pub(crate) fn json_etag(serialized: &str) -> String {
    format!("W/\"{}\"", blake3::hash(serialized.as_bytes()).to_hex())
}

/// 304 when `If-None-Match` already names `etag` (weak or strong) or `*`, otherwise `full()`.
/// Both carry the ETag and content-encoding variation headers.
pub(crate) fn revalidate(
    headers: &HeaderMap,
    etag: &str,
    full: impl FnOnce() -> Response,
) -> Response {
    let mut response = if if_none_match_hits(headers, etag) {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        full()
    };
    if let Ok(value) = HeaderValue::from_str(etag) {
        response.headers_mut().insert(header::ETAG, value);
    }
    response
        .headers_mut()
        .append(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    response
}

pub(super) fn revalidated(
    headers: &HeaderMap,
    body: impl serde::Serialize,
) -> crate::error::AppResult<Response> {
    let body = serde_json::to_string(&body)
        .map_err(|err| crate::error::AppError::internal(err.to_string()))?;
    Ok(revalidated_serialized(headers, body))
}

pub(super) fn revalidated_serialized(headers: &HeaderMap, body: String) -> Response {
    let etag = json_etag(&body);
    let mut response = revalidate(headers, &etag, || {
        ([(header::CONTENT_TYPE, "application/json")], body).into_response()
    });
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

fn if_none_match_hits(headers: &HeaderMap, etag: &str) -> bool {
    let etag = etag.trim_start_matches("W/");
    headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|tags| {
            tags.split(',')
                .map(|tag| tag.trim().trim_start_matches("W/"))
                .any(|tag| tag == etag || tag == "*")
        })
}
