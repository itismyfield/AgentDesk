const PREFIX: &str = "⚠️ 재시작 공백으로";

pub(super) fn is_restart_gap_notice(text: &str) -> bool {
    text.starts_with(PREFIX)
}

pub(super) fn agy_expired(count: usize) -> String {
    format!(
        "{PREFIX} 24시간이 지난 agy 요청 {count}건을 실행하지 않았습니다. 필요하면 다시 보내주세요."
    )
}
