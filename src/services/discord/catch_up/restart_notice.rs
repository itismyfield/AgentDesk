const PREFIX: &str = "⚠️ 재시작 공백으로";

pub(super) fn is_restart_gap_notice(text: &str) -> bool {
    text.starts_with(PREFIX)
}

pub(super) fn expired() -> String {
    format!(
        "{PREFIX} 이 요청을 처리하지 못했습니다. 복구 기한(24시간)이 지났으니 필요하면 다시 보내주세요."
    )
}
