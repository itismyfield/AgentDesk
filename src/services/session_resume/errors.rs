use axum::{Json, http::StatusCode};
use serde_json::json;

use super::ResumeRebindError;

impl ResumeRebindError {
    pub const HOST_UNSUPPORTED_NOTICE: &'static str =
        "이 환경에선 세션을 이어 받을 수 없어요. 원래 채널과 실행 컴퓨터를 확인해 주세요.";

    pub fn into_response(self) -> (StatusCode, Json<serde_json::Value>) {
        let reply = |status, error: String, command: &str| {
            let body = json!({"error": error, "command_error": command});
            (status, Json(body))
        };
        match self {
            Self::SessionNotFound => reply(StatusCode::NOT_FOUND, "session not found".into(),
                "세션을 찾지 못했어요. 이 채널에서 대화를 시작한 뒤 다시 시도해 주세요."),
            Self::ActiveTurn => reply(StatusCode::CONFLICT,
                "channel has an active turn or dispatch; stop it before resuming a previous session".into(),
                "진행 중인 작업이 있어요. 작업이 끝나거나 /stop으로 멈춘 뒤 다시 시도해 주세요."),
            Self::TransitionBusy => {
                let seconds = crate::services::session_transition::SESSION_TRANSITION_LOCK_WAIT_TIMEOUT.as_secs();
                let message = format!("{seconds}초째 채널 세션을 전환 중이에요. 잠시 뒤 /resume을 다시 시도해 주세요.");
                reply(StatusCode::CONFLICT, message.clone(), &message)
            }
            Self::NoPreviousSession => reply(StatusCode::NOT_FOUND,
                "no previous provider session found to resume; pass an explicit session_id".into(),
                "이어 받을 세션이 없어요. 세션 번호(session_id)를 지정해 주세요."),
            Self::MissingCwd => reply(StatusCode::UNPROCESSABLE_ENTITY,
                "target cwd is unknown; supply cwd alongside session_id".into(),
                "작업 폴더를 못 찾았어요. 세션 번호(session_id)와 작업 폴더(cwd)를 지정해 주세요."),
            Self::TargetTranscriptMissing(reason) => reply(StatusCode::UNPROCESSABLE_ENTITY, reason,
                "이 채널에서 이어갈 대화 기록을 확인하지 못했어요. 세션 번호와 작업 폴더를 확인해 주세요."),
            Self::BackgroundSession(id) => {
                let short = id.chars().take(8).collect::<String>();
                let message = format!("실행 중인 Claude Code 백그라운드 세션({short})은 이어 받을 수 없어요. 터미널의 `claude agents`에서 찾아 종료한 뒤 /resume을 다시 시도해 주세요.");
                reply(StatusCode::UNPROCESSABLE_ENTITY, message.clone(), &message)
            }
            Self::HostUnsupported(reason) => reply(StatusCode::CONFLICT,
                format!("/resume is not supported for this session host: {reason}"),
                Self::HOST_UNSUPPORTED_NOTICE),
            Self::Database(error) => reply(StatusCode::INTERNAL_SERVER_ERROR, error,
                "세션 정보를 읽거나 저장하지 못했어요. 잠시 뒤 다시 시도해 주세요."),
            Self::Filesystem(error) => reply(StatusCode::INTERNAL_SERVER_ERROR, error,
                "대화 기록 파일에 접근하지 못했어요. 경로와 접근 권한을 확인해 주세요."),
        }
    }
}
