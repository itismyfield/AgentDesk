const AGY: &str = "⚠️ 24시간 안에 처리하지 못한 agy 요청 ";
const OTHER: &str = "⚠️ 24시간 안에 처리하지 못한 요청 ";
const SUFFIX: &str = "건을 실행하지 않았습니다. 필요하면 다시 보내주세요.";

pub(super) fn is_restart_gap_notice(text: &str) -> bool {
    text.starts_with("⚠️ 재시작 공백으로")
        || text
            .strip_prefix("하루가 지나 글 ")
            .and_then(|s| s.strip_suffix("건을 처리하지 못했어요. 필요하면 다시 보내 주세요."))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        || text
            .strip_prefix(AGY)
            .or_else(|| text.strip_prefix(OTHER))
            .and_then(|tail| tail.strip_suffix(SUFFIX))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

pub(super) fn expired(_agy: bool, count: usize) -> String {
    format!("하루가 지나 글 {count}건을 처리하지 못했어요. 필요하면 다시 보내 주세요.")
}
