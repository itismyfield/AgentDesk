use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;

const CLOSED_MESSAGE: &str =
    "이 링크는 닫혔어요. 일을 마쳤다면 아이메시지로 \"했어\"라고 답해 주세요";

#[derive(Clone, Copy, Debug)]
pub(super) enum HandoffError {
    Forbidden,
    BadRequest,
    Closed,
    Unavailable,
    NodeNotServing,
    WindowClosed,
    DirectOnly,
    InputRefused,
    BackgroundUnavailable,
    NoFocusedTextInput,
}

impl IntoResponse for HandoffError {
    fn into_response(self) -> Response {
        let (status, error) = match self {
            Self::Forbidden => (StatusCode::FORBIDDEN, "handoff_peer_forbidden"),
            Self::BadRequest => (StatusCode::BAD_REQUEST, "invalid_handoff_request"),
            Self::Closed => (StatusCode::GONE, "handoff_closed"),
            Self::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "handoff_unavailable"),
            Self::NodeNotServing => (StatusCode::SERVICE_UNAVAILABLE, "handoff_node_not_serving"),
            Self::WindowClosed => (StatusCode::CONFLICT, "window_closed"),
            Self::DirectOnly => (StatusCode::FORBIDDEN, "direct_only"),
            Self::InputRefused | Self::BackgroundUnavailable => {
                (StatusCode::CONFLICT, "input_refused")
            }
            Self::NoFocusedTextInput => (StatusCode::CONFLICT, "no_focused_text_input"),
        };
        let message = matches!(self, Self::Closed).then_some(CLOSED_MESSAGE);
        (status, Json(json!({"error": error, "message": message}))).into_response()
    }
}
