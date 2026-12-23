use crate::services::terminal_status_formatting::{
    ContextWindowUsage, format_usage_status_segments,
};

pub(crate) fn render_prompt_readiness_panel_line(
    model_label: &str,
    progress_bar: &str,
    usage: Option<String>,
) -> Option<String> {
    usage.map(|usage| format!("  {model_label} │ {progress_bar} │ {usage}"))
}

fn normalize_prompt_readiness_panel_line(line: &str) -> Option<String> {
    let raw_segments = line.trim().split(" │ ").collect::<Vec<_>>();
    let segments = raw_segments
        .iter()
        .map(|segment| segment.trim())
        .collect::<Vec<_>>();
    let model_label = *segments.first()?;
    let model_name = model_label.strip_prefix("🤖 ")?;
    if model_name.is_empty() {
        return None;
    }
    let progress_bar = *segments.get(1)?;
    if progress_bar.is_empty()
        || !progress_bar
            .chars()
            .all(|character| matches!(character, '█' | '░'))
    {
        return None;
    }
    let context_percent = segments.get(2)?.strip_suffix('%')?.parse::<u64>().ok()?;
    let tokens = *raw_segments.get(3)?;
    let (used_lexeme, window_lexeme) = tokens.split_once('/')?;
    let context = ContextWindowUsage {
        used_tokens: parse_compact_tokens(used_lexeme)?,
        window_tokens: parse_compact_tokens(window_lexeme)?,
    };
    if context.window_tokens == 0 {
        return None;
    }
    let rendered_percent = ((u128::from(context.used_tokens.min(context.window_tokens)) * 100)
        / u128::from(context.window_tokens)) as u64;
    if rendered_percent != context_percent
        || !segments.iter().skip(4).all(|segment| {
            ["5h:", "7d:", "7d-F:"]
                .iter()
                .any(|prefix| segment.starts_with(prefix))
        })
    {
        return None;
    }

    let context_usage = format!("ctw: {context_percent}% ({used_lexeme}/{window_lexeme})");
    let usage = format_usage_status_segments(segments.iter().skip(4).copied(), None)
        .map(|quota_usage| format!("{quota_usage} │ {context_usage}"))
        .unwrap_or(context_usage);
    render_prompt_readiness_panel_line(model_label, progress_bar, Some(usage))
}

fn parse_compact_tokens(value: &str) -> Option<u64> {
    const U64_UPPER_EXCLUSIVE: f64 = 18_446_744_073_709_551_616.0;

    let (number, multiplier) = if let Some(value) = value.strip_suffix('K') {
        (value, 1_000.0)
    } else if let Some(value) = value.strip_suffix('M') {
        (value, 1_000_000.0)
    } else {
        if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        return value.parse().ok();
    };
    let (integer, fraction) = number
        .split_once('.')
        .map_or((number, None), |(integer, fraction)| {
            (integer, Some(fraction))
        });
    if integer.is_empty()
        || !integer.bytes().all(|byte| byte.is_ascii_digit())
        || fraction.is_some_and(|fraction| {
            fraction.is_empty() || !fraction.bytes().all(|byte| byte.is_ascii_digit())
        })
    {
        return None;
    }
    let number = number.parse::<f64>().ok()?;
    let scaled = number * multiplier;
    (number.is_finite() && scaled.is_finite() && scaled < U64_UPPER_EXCLUSIVE)
        .then_some(scaled as u64)
}

pub(crate) fn normalize_prompt_readiness_panel_in_capture(pane: &str) -> String {
    pane.lines()
        .map(|line| normalize_prompt_readiness_panel_line(line).unwrap_or_else(|| line.to_string()))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_capture_normalizes_context_panel_through_shared_formatter_4822() {
        let pane = "answer\n────────────────\n❯\n────────────────\n  🤖 Opus(H) │ ███░░░░░░░ │ 26% │ 265K/1.0M │ 5h: 8% (3h0m) │ 7d: 55% (1d23h)";
        let normalized = normalize_prompt_readiness_panel_in_capture(pane);

        assert_eq!(
            normalized,
            "answer\n────────────────\n❯\n────────────────\n  🤖 Opus(H) │ ███░░░░░░░ │ 5h: 8% (3h0m) │ 7d: 55% (1d23h) │ ctw: 26% (265K/1.0M)"
        );
    }
}
