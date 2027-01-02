use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

pub(super) type Reply = (StatusCode, Json<Value>);

const CLOSED_MESSAGE: &str =
    "이 링크는 닫혔어요. 일을 마쳤다면 아이메시지로 \"했어\"라고 답해 주세요";
pub(crate) const BROWSER_TARGET_REQUIRED: &str = "브라우저 창 카드는 기대한 글자(--expect-text)나 ego lite 작업 공간(--ego-space, --ego-tab)이 필요해요.";

#[derive(Clone, Copy, Debug)]
pub(super) enum HandoffError {
    Forbidden,
    BadRequest,
    BrowserTargetRequired,
    Reason(&'static str),
    Remote(&'static str),
    Closed,
    OtherDevice,
    Unavailable,
    NodeNotServing,
    Restarting,
    WindowClosed,
    DirectOnly,
    SecurityPrompt,
    InputRefused,
    NoEffect,
    NoFocusedTextInput,
}

impl From<sqlx::Error> for HandoffError {
    fn from(_: sqlx::Error) -> Self {
        Self::Unavailable
    }
}

pub(super) fn remote_error(message: &str) -> Reply {
    let body = json!({"error":"remote_unavailable", "message":message});
    (StatusCode::SERVICE_UNAVAILABLE, Json(body))
}

impl IntoResponse for HandoffError {
    fn into_response(self) -> Response {
        self.reply().into_response()
    }
}

impl HandoffError {
    pub fn reply(self) -> Reply {
        let (status, error) = match self {
            Self::Forbidden => (StatusCode::FORBIDDEN, "handoff_peer_forbidden"),
            Self::Reason(_) => (StatusCode::BAD_REQUEST, "handoff_reason_required"),
            Self::Remote(message) => return remote_error(message),
            Self::BadRequest => (StatusCode::BAD_REQUEST, "invalid_handoff_request"),
            Self::BrowserTargetRequired => {
                (StatusCode::BAD_REQUEST, "handoff_browser_target_required")
            }
            Self::Closed => (StatusCode::GONE, "handoff_closed"),
            Self::OtherDevice => {
                let body = json!({"error":"handoff_other_device",
                    "message":"이 화면은 처음 연 기기에서만 열려요. 그 기기에서 이어 하거나 에이전트에게 새 카드를 요청해 주세요.",
                    "message_en":"This screen only opens on the device that opened it first. Continue there or ask the agent for a new card."});
                return (StatusCode::GONE, Json(body));
            }
            Self::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "handoff_unavailable"),
            Self::NodeNotServing => (StatusCode::SERVICE_UNAVAILABLE, "handoff_node_not_serving"),
            Self::Restarting => (StatusCode::SERVICE_UNAVAILABLE, "handoff_restart_pending"),
            Self::WindowClosed => (StatusCode::CONFLICT, "window_closed"),
            Self::DirectOnly | Self::SecurityPrompt => (StatusCode::FORBIDDEN, "direct_only"),
            Self::InputRefused | Self::NoEffect => (StatusCode::CONFLICT, "input_refused"),
            Self::NoFocusedTextInput => (StatusCode::CONFLICT, "no_focused_text_input"),
        };
        let message = match self {
            Self::BrowserTargetRequired => Some(BROWSER_TARGET_REQUIRED),
            Self::Reason(message) => Some(message),
            Self::Closed => Some(CLOSED_MESSAGE),
            Self::Restarting => Some("배포나 재시작이 끝난 뒤 다시 요청해 주세요."),
            _ => None,
        };
        (status, Json(json!({"error": error, "message": message})))
    }
}
