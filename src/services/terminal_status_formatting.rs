//! Shared formatting for live-turn and completion status subtext.

const SUBTEXT_PREFIX: &str = "-# ";

/// Prefix every non-empty status line with Discord's subtext marker.
pub fn format_subtext_lines<'a>(lines: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    lines
        .into_iter()
        .filter_map(|line| {
            let line = line.trim();
            (!line.is_empty()).then(|| {
                if line.starts_with(SUBTEXT_PREFIX) {
                    line.to_string()
                } else {
                    format!("{SUBTEXT_PREFIX}{line}")
                }
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_subtext_formatter_is_idempotent_4822() {
        assert_eq!(
            format_subtext_lines(["⠙ 진행 중", "-# 턴 시작 : now", ""]),
            vec!["-# ⠙ 진행 중", "-# 턴 시작 : now"]
        );
    }
}
