use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use std::future::Future;

use crate::domain::memory::MemoryBackendKind;
use crate::services::channel_roles::resolve_memory_settings;
use crate::services::memory::sanitize_memento_workspace_segment;
use crate::utils::format::normalize_whitespace;

const MAX_SUMMARY_CHARS: usize = 220;
const MAX_FEEDBACK_CHARS: usize = 240;
const MAX_CONTENT_CHARS: usize = 900;

#[derive(Clone, Debug, Serialize)]
struct RetrospectiveMemoryPayload {
    content: String,
    topic: String,
    #[serde(rename = "type")]
    kind: String,
    keywords: Vec<String>,
    source: String,
    workspace: String,
    #[serde(rename = "agentId")]
    agent_id: String,
    #[serde(rename = "caseId")]
    case_id: String,
    goal: String,
    outcome: String,
    phase: String,
    #[serde(rename = "resolutionStatus")]
    resolution_status: String,
    #[serde(rename = "assertionStatus")]
    assertion_status: String,
    #[serde(rename = "contextSummary")]
    context_summary: String,
}

#[derive(Clone, Debug)]
struct RetrospectiveDraft {
    dispatch_id: String,
    terminal_status: String,
    issue_number: Option<i64>,
    repo_id: Option<String>,
    title: String,
    review_round: i64,
    review_notes: Option<String>,
    duration_seconds: Option<i64>,
    success: bool,
    result_json: String,
    memory_payload: RetrospectiveMemoryPayload,
}

pub(crate) fn record_card_retrospective_json(
    pg_pool: Option<&PgPool>,
    card_id: &str,
    terminal_status: &str,
) -> String {
    match record_card_retrospective(pg_pool, card_id, terminal_status) {
        Ok(value) => value.to_string(),
        Err(error) => json!({
            "ok": false,
            "error": error,
        })
        .to_string(),
    }
}

fn record_card_retrospective(
    pg_pool: Option<&PgPool>,
    card_id: &str,
    terminal_status: &str,
) -> Result<Value, String> {
    // PG card_retrospectives rows are authoritative once a pool is attached.
    let card_id = card_id.trim().to_string();
    let terminal_status = terminal_status.trim().to_string();

    if card_id.is_empty() {
        return Err("card_id is required".to_string());
    }
    if terminal_status.is_empty() {
        return Err("terminal_status is required".to_string());
    }

    if let Some(pg_pool) = pg_pool.cloned() {
        return run_async_bridge_pg(&pg_pool, move |pool| async move {
            record_card_retrospective_pg(&pool, &card_id, &terminal_status).await
        });
    }

    Err("postgres backend is unavailable".to_string())
}

async fn record_card_retrospective_pg(
    pg_pool: &PgPool,
    card_id: &str,
    terminal_status: &str,
) -> Result<Value, String> {
    let sync_settings = resolve_memory_settings(None, None);
    let sync_backend = Some(sync_settings.backend.as_str());
    let sync_status = automatic_memory_sync_status(sync_settings.backend);

    let Some(draft) = build_retrospective_draft_pg(pg_pool, card_id, terminal_status).await? else {
        return Ok(json!({
            "ok": true,
            "skipped": true,
            "reason": "no_completed_dispatch_result",
        }));
    };

    let retrospective_id = uuid::Uuid::new_v4().to_string();
    let memory_payload_json = serde_json::to_value(&draft.memory_payload)
        .map_err(|err| format!("serialize memory payload: {err}"))?;
    let result_json_value =
        parse_result_json_value(&draft.result_json, "retrospective draft result_json");

    let inserted = sqlx::query(
        "INSERT INTO card_retrospectives (
            id, card_id, dispatch_id, terminal_status, repo_id, issue_number, title, topic,
            content, review_round, review_notes, duration_seconds, success, result_json,
            memory_payload, sync_backend, sync_status, created_at, updated_at
         ) VALUES (
            $1, $2, $3, $4, $5, $6, $7, $8,
            $9, $10, $11, $12, $13, $14,
            $15, $16, $17, NOW(), NOW()
         )
         ON CONFLICT (card_id, dispatch_id, terminal_status) DO NOTHING",
    )
    .bind(&retrospective_id)
    .bind(card_id)
    .bind(&draft.dispatch_id)
    .bind(&draft.terminal_status)
    .bind(&draft.repo_id)
    .bind(draft.issue_number)
    .bind(&draft.title)
    .bind(&draft.memory_payload.topic)
    .bind(&draft.memory_payload.content)
    .bind(draft.review_round)
    .bind(&draft.review_notes)
    .bind(draft.duration_seconds)
    .bind(draft.success)
    .bind(result_json_value)
    .bind(memory_payload_json)
    .bind(sync_backend)
    .bind(sync_status)
    .execute(pg_pool)
    .await
    .map_err(|err| format!("insert card_retrospectives: {err}"))?
    .rows_affected();

    if inserted == 0 {
        return Ok(json!({
            "ok": true,
            "skipped": true,
            "reason": "duplicate",
        }));
    }

    // Keep the operational retrospective in PostgreSQL, but never turn its
    // mechanically assembled summary into a Memento episode. A new dispatch,
    // duration, or review round is not evidence of new durable knowledge.
    // Agents can still explicitly remember/amend facts or lessons they learned.

    Ok(json!({
        "ok": true,
        "skipped": false,
        "retrospective_id": retrospective_id,
        "dispatch_id": draft.dispatch_id,
        "sync_backend": sync_backend,
        "sync_status": sync_status,
    }))
}

fn automatic_memory_sync_status(backend: MemoryBackendKind) -> &'static str {
    match backend {
        MemoryBackendKind::Memento => "skipped_no_new_knowledge",
        _ => "skipped_backend",
    }
}

fn run_async_bridge_pg<F, T>(
    pool: &PgPool,
    future_factory: impl FnOnce(PgPool) -> F + Send + 'static,
) -> Result<T, String>
where
    F: Future<Output = Result<T, String>> + Send + 'static,
    T: Send + 'static,
{
    crate::utils::async_bridge::block_on_pg_result(pool, future_factory, |error| error)
}

async fn build_retrospective_draft_pg(
    pg_pool: &PgPool,
    card_id: &str,
    terminal_status: &str,
) -> Result<Option<RetrospectiveDraft>, String> {
    let card = sqlx::query(
        "SELECT kc.title,
                kc.github_issue_number::BIGINT AS github_issue_number,
                kc.repo_id,
                GREATEST(COALESCE(crs.review_round, 0), COALESCE(kc.review_round, 0))::BIGINT AS review_round,
                kc.review_notes
         FROM kanban_cards kc
         LEFT JOIN card_review_state crs ON crs.card_id = kc.id
         WHERE kc.id = $1",
    )
    .bind(card_id)
    .fetch_one(pg_pool)
    .await
    .map_err(|err| format!("load card retrospective source: {err}"))?;

    let latest_dispatch = sqlx::query(
        "SELECT id,
                dispatch_type,
                result,
                ROUND(EXTRACT(EPOCH FROM (COALESCE(completed_at, updated_at, created_at) - created_at)))::BIGINT AS duration_seconds
         FROM task_dispatches
         WHERE kanban_card_id = $1
           AND status = 'completed'
           AND result IS NOT NULL
           AND BTRIM(result) <> ''
         ORDER BY COALESCE(completed_at, updated_at, created_at) DESC, id DESC
         LIMIT 1",
    )
    .bind(card_id)
    .fetch_optional(pg_pool)
    .await
    .map_err(|err| format!("load latest dispatch result: {err}"))?;

    let Some(latest_dispatch) = latest_dispatch else {
        return Ok(None);
    };

    let title_raw = card
        .try_get::<String, _>("title")
        .map_err(|err| format!("decode retrospective title: {err}"))?;
    let issue_number = card
        .try_get::<Option<i64>, _>("github_issue_number")
        .map_err(|err| format!("decode retrospective issue number: {err}"))?;
    let repo_id = card
        .try_get::<Option<String>, _>("repo_id")
        .map_err(|err| format!("decode retrospective repo id: {err}"))?;
    let review_round = card
        .try_get::<i64, _>("review_round")
        .map_err(|err| format!("decode retrospective review round: {err}"))?;
    let review_notes_raw = card
        .try_get::<Option<String>, _>("review_notes")
        .map_err(|err| format!("decode retrospective review notes: {err}"))?;

    let dispatch_id = latest_dispatch
        .try_get::<String, _>("id")
        .map_err(|err| format!("decode retrospective dispatch id: {err}"))?;
    let dispatch_type = latest_dispatch
        .try_get::<Option<String>, _>("dispatch_type")
        .map_err(|err| format!("decode retrospective dispatch type: {err}"))?;
    let result_json = latest_dispatch
        .try_get::<String, _>("result")
        .map_err(|err| format!("decode retrospective dispatch result: {err}"))?;
    let duration_seconds = latest_dispatch
        .try_get::<Option<i64>, _>("duration_seconds")
        .map_err(|err| format!("decode retrospective dispatch duration: {err}"))?;

    let result_value =
        parse_result_json_value(&result_json, "postgres dispatch retrospective result");
    let title = normalize_whitespace(&title_raw);
    let review_notes = review_notes_raw
        .as_deref()
        .map(normalize_whitespace)
        .filter(|value| !value.is_empty());
    let summary = extract_summary_from_result(&result_value)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| title.clone());
    let success = terminal_status.trim().eq_ignore_ascii_case("done");
    let issue_label = issue_number
        .map(|value| format!("#{value}"))
        .unwrap_or_else(|| format!("card {card_id}"));
    let status_label = if success { "성공" } else { "실패" };
    let content = build_retrospective_content(
        &issue_label,
        &title,
        &summary,
        review_round,
        review_notes.as_deref(),
        duration_seconds,
        status_label,
    );
    let topic = issue_number
        .map(|value| format!("issue-{value}"))
        .unwrap_or_else(|| default_topic_from_title(&title));
    let workspace = repo_id
        .as_deref()
        .map(sanitize_memento_workspace_segment)
        .unwrap_or_else(|| "agentdesk".to_string());
    let dispatch_label = dispatch_type
        .as_deref()
        .map(normalize_whitespace)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "implementation".to_string());
    let keywords = build_keywords(issue_number, &title, &dispatch_label, success);

    Ok(Some(RetrospectiveDraft {
        dispatch_id: dispatch_id.clone(),
        terminal_status: terminal_status.trim().to_string(),
        issue_number,
        repo_id,
        title: title.clone(),
        review_round,
        review_notes,
        duration_seconds: duration_seconds.filter(|value| *value > 0),
        success,
        result_json,
        memory_payload: RetrospectiveMemoryPayload {
            content,
            topic,
            kind: "episode".to_string(),
            keywords,
            source: format!("card:{card_id}/dispatch:{dispatch_id}"),
            workspace,
            agent_id: "default".to_string(),
            case_id: issue_number
                .map(|value| format!("issue-{value}"))
                .unwrap_or_else(|| card_id.to_string()),
            goal: title.clone(),
            outcome: format!("{status_label} 종료"),
            phase: "retrospective".to_string(),
            resolution_status: if success {
                "resolved".to_string()
            } else {
                "abandoned".to_string()
            },
            assertion_status: "verified".to_string(),
            context_summary: format!(
                "Kanban terminal retrospective for {issue_label} after a completed {dispatch_label} dispatch."
            ),
        },
    }))
}

fn build_retrospective_content(
    issue_label: &str,
    title: &str,
    summary: &str,
    review_round: i64,
    review_notes: Option<&str>,
    duration_seconds: Option<i64>,
    status_label: &str,
) -> String {
    let mut segments = vec![
        format!("AgentDesk 이슈 {issue_label} ({title}) 작업은 {status_label}으로 종료되었다."),
        format!("핵심 작업 요약: {}.", trim_trailing_punctuation(summary)),
    ];

    let mut trailing = Vec::new();
    if review_round > 0 {
        trailing.push(format!("review {}라운드", review_round));
    }
    if let Some(duration) = format_duration(duration_seconds) {
        trailing.push(format!("소요 시간 {}", duration));
    }
    if let Some(notes) = review_notes
        .map(|value| truncate_chars(value, MAX_FEEDBACK_CHARS))
        .filter(|value| !value.is_empty())
    {
        trailing.push(format!(
            "주요 review feedback {}",
            trim_trailing_punctuation(&notes)
        ));
    }
    if !trailing.is_empty() {
        segments.push(format!("{}.", trailing.join(", ")));
    }

    truncate_chars(&segments.join(" "), MAX_CONTENT_CHARS)
}

fn build_keywords(
    issue_number: Option<i64>,
    title: &str,
    dispatch_type: &str,
    success: bool,
) -> Vec<String> {
    let mut keywords = Vec::new();
    if let Some(issue_number) = issue_number {
        keywords.push(format!("issue-{issue_number}"));
    }
    keywords.push(dispatch_type.to_ascii_lowercase());
    keywords.push(if success { "success" } else { "failure" }.to_string());
    for token in title
        .split(|ch: char| !ch.is_alphanumeric())
        .map(str::trim)
        .filter(|part| part.len() >= 3)
    {
        let lowered = token.to_ascii_lowercase();
        if !keywords.iter().any(|existing| existing == &lowered) {
            keywords.push(lowered);
        }
        if keywords.len() >= 6 {
            break;
        }
    }
    keywords
}

fn extract_summary_from_result(value: &Value) -> Option<String> {
    const PREFERRED_KEYS: &[&str] = &[
        "summary",
        "work_summary",
        "result_summary",
        "task_summary",
        "completion_summary",
        "outcome",
        "message",
        "final_message",
        "notes",
        "content",
    ];

    match value {
        Value::String(text) => {
            let normalized = normalize_whitespace(text);
            if normalized.is_empty() {
                None
            } else {
                Some(truncate_chars(&normalized, MAX_SUMMARY_CHARS))
            }
        }
        Value::Object(map) => {
            for key in PREFERRED_KEYS {
                if let Some(summary) = map.get(*key).and_then(extract_summary_from_result) {
                    return Some(summary);
                }
            }
            map.values().find_map(extract_summary_from_result)
        }
        Value::Array(items) => items.iter().find_map(extract_summary_from_result),
        _ => None,
    }
}

fn default_topic_from_title(title: &str) -> String {
    let joined = title
        .split_whitespace()
        .take(6)
        .collect::<Vec<_>>()
        .join("-");
    if joined.trim().is_empty() {
        "card-retrospective".to_string()
    } else {
        sanitize_memento_workspace_segment(&joined)
    }
}

fn parse_result_json_value(raw: &str, context: &'static str) -> Value {
    match serde_json::from_str::<Value>(raw) {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(
                "[retrospectives] malformed JSON in {context}; falling back to string value: {error}"
            );
            Value::String(normalize_whitespace(raw))
        }
    }
}

fn trim_trailing_punctuation(value: &str) -> String {
    value
        .trim()
        .trim_end_matches(|ch: char| matches!(ch, '.' | '!' | '?'))
        .to_string()
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    if max_chars <= 3 {
        return value.chars().take(max_chars).collect();
    }
    let mut shortened = value.chars().take(max_chars - 3).collect::<String>();
    shortened.push_str("...");
    shortened
}

fn format_duration(duration_seconds: Option<i64>) -> Option<String> {
    let total_seconds = duration_seconds?;
    if total_seconds <= 0 {
        return None;
    }
    let total_minutes = (total_seconds + 59) / 60;
    if total_minutes < 60 {
        return Some(format!("{total_minutes}분"));
    }
    let hours = total_minutes / 60;
    let minutes = total_minutes % 60;
    if minutes == 0 {
        Some(format!("{hours}시간"))
    } else {
        Some(format!("{hours}시간 {minutes}분"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shared_pg_bridge_preserves_factory_error_pg() {
        use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

        let definitions = |source: &str| {
            source
                .lines()
                .take_while(|line| *line != "#[cfg(test)]")
                .filter(|line| line.contains("fn run_async_bridge_pg<"))
                .count()
        };
        let local_definitions = [
            include_str!("../engine/ops/auto_queue_ops.rs"),
            include_str!("../engine/ops/db_ops.rs"),
            include_str!("../engine/ops/dm_reply_ops.rs"),
            include_str!("../engine/ops/kanban_ops.rs"),
            include_str!("retrospectives.rs"),
        ]
        .into_iter()
        .map(definitions)
        .sum::<usize>();
        assert_eq!(local_definitions, 0);
        assert_eq!(definitions(include_str!("../utils/async_bridge.rs")), 1);

        let options = PgConnectOptions::new().host("127.0.0.1").port(1);
        let pool = PgPoolOptions::new().connect_lazy_with(options);
        let result: Result<(), String> = tokio::spawn(async move {
            run_async_bridge_pg(&pool, |_| async { Err(" 회고 실패\n".to_owned()) })
        })
        .await
        .unwrap();
        assert_eq!(result, Err(" 회고 실패\n".to_owned()));
    }

    #[test]
    fn reports_and_memento_share_whitespace_normalization() {
        assert_eq!(
            normalize_whitespace("\t회고\n보고\u{00a0}기록\u{2003}보존\r\n"),
            "회고 보고 기록 보존"
        );
        assert_eq!(normalize_whitespace(""), "");
        assert_eq!(normalize_whitespace("\t\u{2003}\n"), "");

        let local_definitions = [
            include_str!("../server/routes/escalation.rs"),
            include_str!("retrospectives.rs"),
            include_str!("memory/memento.rs"),
        ]
        .iter()
        .map(|source| {
            source
                .lines()
                .take_while(|line| *line != "#[cfg(test)]")
                .filter(|line| line.contains("fn normalize_whitespace("))
                .count()
        })
        .sum::<usize>();
        assert_eq!(
            local_definitions, 0,
            "found {local_definitions} local whitespace normalizers"
        );
    }

    #[test]
    fn terminal_summary_without_new_knowledge_never_queues_memory_sync() {
        // An identical outcome can receive a different dispatch id, elapsed
        // duration, or review count. None should trigger a new memory episode.
        let original = build_retrospective_content(
            "#42",
            "Fix writer",
            "No new findings",
            1,
            None,
            Some(60),
            "성공",
        );
        let repeated = build_retrospective_content(
            "#42",
            "Fix writer",
            "No new findings",
            2,
            None,
            Some(180),
            "성공",
        );
        assert_ne!(original, repeated);
        assert_eq!(
            automatic_memory_sync_status(MemoryBackendKind::Memento),
            "skipped_no_new_knowledge",
        );
    }

    #[test]
    fn retrospective_content_remains_available_for_local_audit() {
        let content = build_retrospective_content(
            "#42",
            "Fix writer",
            "Receipt persisted before retry",
            1,
            Some("Verified family facts remain writable"),
            Some(60),
            "성공",
        );
        assert!(content.contains("Receipt persisted before retry"));
        assert!(content.contains("Verified family facts remain writable"));
        assert!(content.contains("1분"));
        assert_eq!(
            automatic_memory_sync_status(MemoryBackendKind::File),
            "skipped_backend",
        );
    }
}
