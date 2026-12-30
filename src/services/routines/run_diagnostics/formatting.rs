use super::super::runtime::RoutineRunOutcome;
use super::super::store::RoutineRecord;
use super::super::text::{compact, compact_multiline};
use chrono::Datelike;
use serde_json::Value;

pub(super) fn run_section(title: &str, name: &str, run_id: &str, details: &str) -> String {
    let body = format!(
        "[기본]\nroutine: {}\nrun: {}\n{details}",
        compact(name, 80),
        short_id(run_id),
    );
    format!(
        "[{}] {title}\n{}",
        routine_log_timestamp(),
        sanitize_code_block(&body)
    )
}

pub(super) fn checkpoint_state_summary(cp: &Value) -> String {
    let mut state_counts: std::collections::BTreeMap<&str, usize> =
        std::collections::BTreeMap::new();
    if let Some(candidates) = cp.get("candidates").and_then(Value::as_object) {
        for candidate in candidates.values() {
            let state = candidate
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            *state_counts.entry(state).or_insert(0) += 1;
        }
    }
    let mut parts: Vec<String> = state_counts
        .iter()
        .map(|(state, count)| format!("{state}:{count}"))
        .collect();
    if let Some(latest_rec) = cp
        .get("recommendations")
        .and_then(Value::as_array)
        .and_then(|recs| recs.last())
        && let Some(pattern_id) = latest_rec["pattern_id"]
            .as_str()
            .filter(|id| !id.is_empty())
    {
        let mut line = format!("최근 추천: {}", compact(pattern_id, 60));
        if let Some(summary) = latest_rec
            .get("outcome_summary")
            .or_else(|| latest_rec.get("decision_summary"))
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
        {
            line.push_str(" - ");
            line.push_str(&compact(summary, 120));
        }
        parts.push(line);
    }
    if parts.is_empty() {
        "비어 있음".to_string()
    } else {
        parts.join(" / ")
    }
}

pub(super) fn nonempty(text: Option<&str>) -> Option<&str> {
    text.filter(|value| !value.trim().is_empty())
}

pub(in crate::services::routines) fn run_outcome_section(
    routine: &RoutineRecord,
    outcome: &RoutineRunOutcome,
    discord_log_warning: Option<&str>,
) -> String {
    let result = outcome.result_json.as_ref().unwrap_or(&Value::Null);
    let mut details = format!(
        "action: \"{}\"\nstatus: \"{}\"",
        outcome.action, outcome.status
    );
    let agent = result
        .get("agent_id")
        .or_else(|| result.get("failed_agent_id"));
    for (label, value, limit) in [
        ("error", outcome.error.as_deref(), 160),
        ("agent", agent.and_then(Value::as_str), 80),
        ("attempt", result["attempt_kind"].as_str(), 40),
    ] {
        if let Some(text) = nonempty(value) {
            details.push_str(&format!("\n{label}: {}", compact(text, limit)));
        }
    }
    if let Some(count) = result["retry_count"].as_i64() {
        details.push_str(&format!("\nretry_count: {count}"));
    }
    if let Some(warning) = nonempty(discord_log_warning) {
        details.push_str(&format!("\ndiscord_log_warning: {}", compact(warning, 160)));
    }
    let summary = ["outcome_summary", "summary", "reason", "error"]
        .into_iter()
        .find_map(|key| nonempty(result[key].as_str()));
    if let Some(summary) = summary {
        details.push_str(&format!("\n\n[요약]\nresult: {}", compact(summary, 220)));
    }
    if let Some(response) = nonempty(result["assistant_message_preview"].as_str()) {
        let preview = compact_multiline(response, 900);
        details.push_str(&format!("\n\n[에이전트 응답]\npreview: {preview}"));
    }
    let title = "예약 작업 실행 결과";
    run_section(title, &routine.name, &outcome.run_id, &details)
}

pub(in crate::services::routines) fn routine_log_block_message(
    title: &str,
    sections: Vec<(&str, Vec<String>)>,
) -> String {
    let body = sections
        .into_iter()
        .filter(|(_, lines)| !lines.is_empty())
        .map(|(section, lines)| format!("[{section}]\n{}", lines.join("\n")))
        .collect::<Vec<_>>()
        .join("\n\n");
    format!(
        "[{}] {title}\n```text\n{}\n```",
        routine_log_timestamp(),
        sanitize_code_block(&body)
    )
}

pub(in crate::services::routines) fn field_line(label: &str, value: impl AsRef<str>) -> String {
    format!("{label}: {}", value.as_ref())
}

fn sanitize_code_block(value: &str) -> String {
    value.replace("```", "'''")
}

pub(in crate::services::routines) fn script_ref_for_message(
    value: &str,
    max_chars: usize,
) -> String {
    compact(&value.replace('/', " / "), max_chars)
}

fn routine_log_timestamp() -> String {
    let now = chrono::Utc::now().with_timezone(&chrono_tz::Asia::Seoul);
    format!(
        "{} {} {}",
        now.format("%Y-%m-%d"),
        korean_weekday(now.weekday()),
        now.format("%H:%M:%S")
    )
}

fn korean_weekday(weekday: chrono::Weekday) -> &'static str {
    match weekday {
        chrono::Weekday::Mon => "월",
        chrono::Weekday::Tue => "화",
        chrono::Weekday::Wed => "수",
        chrono::Weekday::Thu => "목",
        chrono::Weekday::Fri => "금",
        chrono::Weekday::Sat => "토",
        chrono::Weekday::Sun => "일",
    }
}

pub(in crate::services::routines) fn short_id(value: &str) -> String {
    value.chars().take(8).collect()
}
