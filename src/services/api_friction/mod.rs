mod issues;

use serde::Serialize;
use sqlx::PgPool;
use std::collections::BTreeSet;

use crate::domain::memory::{MemoryBackendKind, ResolvedMemorySettings};
use crate::services::channel_roles::resolve_memory_settings;
use crate::services::memory::{MementoBackend, MementoRememberRequest, TokenUsage};

use self::issues::DEFAULT_API_FRICTION_REPO;
pub use self::issues::process_api_friction_patterns;

#[derive(Clone, Debug)]
pub struct ApiFrictionRecordContext<'a> {
    pub channel_id: u64,
    pub session_key: Option<&'a str>,
    pub dispatch_id: Option<&'a str>,
    pub provider: &'a str,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApiFrictionRecordResult {
    pub memory_errors: Vec<String>,
    pub token_usage: TokenUsage,
}

pub async fn record_api_friction_reports(
    pg_pool: Option<&PgPool>,
    memory_settings: &ResolvedMemorySettings,
    context: ApiFrictionRecordContext<'_>,
    reports: &[ApiFrictionReport],
) -> Result<ApiFrictionRecordResult, String> {
    let mut result = ApiFrictionRecordResult::default();
    if reports.is_empty() {
        return Ok(result);
    }
    let pool = pg_pool.ok_or(
        "postgres pool is required for API friction capture; sqlite fallback is unavailable",
    )?;
    let source = load_source_context_pg(pool, context.dispatch_id, context.session_key).await?;
    let event_ids = store_api_friction_events_pg(pool, &source, &context, reports).await?;
    let backend = memory_backend_for_friction(memory_settings).map(MementoBackend::new);
    for (report, event_id) in reports.iter().zip(&event_ids) {
        let Some(backend) = backend.as_ref() else {
            let reason = "memento backend is not active for API friction";
            mark_event_memory_status_pg(pool, event_id, "skipped_backend", Some(reason)).await;
            continue;
        };
        let request = build_memento_request(&source, report, context.dispatch_id);
        match backend.remember(request).await {
            Ok(token_usage) => {
                result.token_usage.saturating_add_assign(token_usage);
                mark_event_memory_status_pg(pool, event_id, "stored", None).await;
            }
            Err(error) => {
                mark_event_memory_status_pg(pool, event_id, "failed", Some(&error)).await;
                result.memory_errors.push(error);
            }
        }
    }
    Ok(result)
}

const MAX_REPORT_FIELD_CHARS: usize = 240;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ApiFrictionReport {
    pub endpoint: String,
    pub friction_type: String,
    pub summary: String,
    pub workaround: Option<String>,
    pub suggested_fix: Option<String>,
    pub docs_category: Option<String>,
    pub keywords: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApiFrictionExtraction {
    pub cleaned_response: String,
    pub reports: Vec<ApiFrictionReport>,
    pub parse_errors: Vec<String>,
}

pub fn extract_api_friction_reports(full_response: &str) -> ApiFrictionExtraction {
    let mut cleaned_lines = Vec::new();
    let mut reports = Vec::new();
    let mut parse_errors = Vec::new();

    for line in full_response.lines() {
        let trimmed = line.trim();
        let Some(payload) = trimmed.strip_prefix("API_FRICTION:") else {
            cleaned_lines.push(line.to_string());
            continue;
        };

        match serde_json::from_str(payload.trim())
            .map_err(|err| err.to_string())
            .and_then(|raw| ApiFrictionReport::from_json(&raw))
        {
            Ok(report) => reports.push(report),
            Err(error) => {
                parse_errors.push(format!("invalid API_FRICTION marker: {error}"));
                cleaned_lines.push(line.to_string());
            }
        }
    }

    ApiFrictionExtraction {
        cleaned_response: normalize_cleaned_response(&cleaned_lines.join("\n")),
        reports,
        parse_errors,
    }
}

impl ApiFrictionReport {
    fn from_json(raw: &serde_json::Value) -> Result<Self, String> {
        let text = |names: &[&str], limit| {
            names
                .iter()
                .map(|name| &raw[*name])
                .find(|value| !value.is_null())
                .map(|value| {
                    value
                        .as_str()
                        .ok_or(format!("{} must be a string", names[0]))
                })
                .transpose()
                .map(|value| {
                    value
                        .map(|value| clean_text_field(value, limit))
                        .filter(|value| !value.is_empty())
                })
        };
        let required = |names: &[&str], limit| {
            text(names, limit)?.ok_or_else(|| format!("{} is required", names[0]))
        };
        let mut report = Self {
            endpoint: required(&["endpoint", "area", "surface"], MAX_REPORT_FIELD_CHARS)?,
            friction_type: required(
                &[
                    "friction_type",
                    "frictionType",
                    "friction_type_camel",
                    "type",
                    "kind",
                ],
                80,
            )?,
            summary: required(&["summary"], MAX_REPORT_FIELD_CHARS)?,
            workaround: text(&["workaround", "workaround_method"], MAX_REPORT_FIELD_CHARS)?,
            suggested_fix: text(
                &["suggested_fix", "suggestedFix", "suggested_fix_camel"],
                MAX_REPORT_FIELD_CHARS,
            )?,
            docs_category: text(
                &["docs_category", "docsCategory", "docs_category_camel"],
                80,
            )?,
            keywords: Vec::new(),
        };
        let explicit: Option<Vec<String>> = serde_json::from_value(raw["keywords"].clone())
            .map_err(|err| format!("keywords: {err}"))?;
        report.keywords = [&report.endpoint, &report.friction_type]
            .into_iter()
            .chain(&report.workaround)
            .chain(&report.docs_category)
            .chain(explicit.iter().flatten())
            .map(|value| clean_text_field(value, 80))
            .filter(|value| !value.is_empty())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        Ok(report)
    }
}

fn normalize_cleaned_response(text: &str) -> String {
    let collapsed = text
        .lines()
        .scan(false, |last_blank, line| {
            let is_blank = line.trim().is_empty();
            if is_blank && *last_blank {
                return Some(None);
            }
            *last_blank = is_blank;
            Some(Some(line))
        })
        .flatten()
        .collect::<Vec<_>>()
        .join("\n");
    collapsed.trim().to_string()
}

fn clean_text_field(value: &str, limit: usize) -> String {
    let words: Vec<_> = value.split_whitespace().collect();
    truncate_chars(&words.join(" "), limit)
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    let mut chars = value.chars();
    let truncated = chars.by_ref().take(max_chars).collect::<String>();
    if chars.next().is_some() {
        format!("{}...", truncated.trim_end())
    } else {
        truncated
    }
}

#[derive(Clone, Debug, Default, sqlx::FromRow)]
struct SourceContext {
    card_id: Option<String>,
    repo_id: Option<String>,
    issue_number: Option<i64>,
    task_summary: Option<String>,
    agent_id: Option<String>,
}

async fn load_dispatch_source_context_pg(
    pool: &PgPool,
    dispatch_id: &str,
) -> Result<Option<SourceContext>, String> {
    sqlx::query_as(
        "SELECT td.kanban_card_id AS card_id,
                kc.repo_id,
                kc.github_issue_number AS issue_number,
                COALESCE(NULLIF(TRIM(kc.title), ''), NULLIF(TRIM(td.title), '')) AS task_summary,
                td.to_agent_id AS agent_id
         FROM task_dispatches td
         LEFT JOIN kanban_cards kc
           ON kc.id = td.kanban_card_id
         WHERE td.id = $1",
    )
    .bind(dispatch_id)
    .fetch_optional(pool)
    .await
    .map_err(|err| format!("load task_dispatches source context: {err}"))
}

async fn load_source_context_pg(
    pg_pool: &PgPool,
    dispatch_id: Option<&str>,
    session_key: Option<&str>,
) -> Result<SourceContext, String> {
    if let Some(dispatch_id) = dispatch_id
        && let Some(context) = load_dispatch_source_context_pg(pg_pool, dispatch_id).await?
    {
        return Ok(context);
    }

    let Some(session_key) = session_key else {
        return Ok(SourceContext::default());
    };
    let session: Option<(Option<String>, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT agent_id, active_dispatch_id, session_info
             FROM sessions
             WHERE session_key = $1",
    )
    .bind(session_key)
    .fetch_optional(pg_pool)
    .await
    .map_err(|err| format!("load sessions source context: {err}"))?;
    let Some((agent_id, active_dispatch_id, session_info)) = session else {
        return Ok(SourceContext::default());
    };
    let mut source = match active_dispatch_id {
        Some(id) => load_dispatch_source_context_pg(pg_pool, &id).await?,
        None => None,
    }
    .unwrap_or_default();
    source.agent_id = source.agent_id.or(agent_id);
    source.task_summary = source.task_summary.or(session_info);
    Ok(source)
}

async fn store_api_friction_events_pg(
    pool: &PgPool,
    source: &SourceContext,
    context: &ApiFrictionRecordContext<'_>,
    reports: &[ApiFrictionReport],
) -> Result<Vec<String>, String> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|err| format!("begin api_friction transaction: {err}"))?;
    let mut event_ids = Vec::with_capacity(reports.len());
    for report in reports {
        let event_id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO api_friction_events (
                id, fingerprint, endpoint, friction_type, summary, workaround, suggested_fix,
                docs_category, keywords_json, payload_json, session_key, channel_id, provider,
                dispatch_id, card_id, repo_id, github_issue_number, task_summary, agent_id,
                memory_backend
             ) VALUES (
                $1, $2, $3, $4, $5, $6, $7,
                $8, $9, $10, $11, $12, $13,
                $14, $15, $16, $17, $18, $19,
                $20
             )",
        )
        .bind(&event_id)
        .bind(build_fingerprint(&report.endpoint, &report.friction_type))
        .bind(&report.endpoint)
        .bind(&report.friction_type)
        .bind(&report.summary)
        .bind(&report.workaround)
        .bind(&report.suggested_fix)
        .bind(&report.docs_category)
        .bind(sqlx::types::Json(&report.keywords))
        .bind(sqlx::types::Json(report))
        .bind(context.session_key)
        .bind(context.channel_id.to_string())
        .bind(context.provider)
        .bind(context.dispatch_id)
        .bind(&source.card_id)
        .bind(
            source
                .repo_id
                .as_deref()
                .unwrap_or(DEFAULT_API_FRICTION_REPO),
        )
        .bind(source.issue_number)
        .bind(&source.task_summary)
        .bind(&source.agent_id)
        .bind("memento")
        .execute(&mut *tx)
        .await
        .map_err(|err| format!("insert api_friction_events: {err}"))?;
        event_ids.push(event_id);
    }
    tx.commit()
        .await
        .map_err(|err| format!("commit api_friction transaction: {err}"))?;
    Ok(event_ids)
}

fn normalize_fingerprint_part(value: &str) -> String {
    value
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .to_ascii_lowercase()
}

fn build_fingerprint(endpoint: &str, friction_type: &str) -> String {
    let endpoint = normalize_fingerprint_part(endpoint);
    let friction_type = normalize_fingerprint_part(friction_type);
    format!("{endpoint}::{friction_type}")
}

const MAX_MEMORY_CONTENT_CHARS: usize = 900;

fn build_memento_request(
    source_context: &SourceContext,
    report: &ApiFrictionReport,
    dispatch_id: Option<&str>,
) -> MementoRememberRequest {
    let source = [
        dispatch_id.map(|value| format!("dispatch:{value}")),
        source_context
            .card_id
            .as_deref()
            .map(|value| format!("card:{value}")),
        source_context
            .issue_number
            .map(|value| format!("issue:{value}")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("/");

    let repo_workspace = source_context
        .repo_id
        .as_deref()
        .and_then(|value| value.split('/').next_back())
        .map(crate::services::memory::sanitize_memento_workspace_segment)
        .unwrap_or_else(|| "agentdesk".to_string());

    let content = truncate_chars(
        &format!(
            "API friction on {} ({})\nSummary: {}\nWorkaround: {}\nSuggested fix: {}\nTask: {}",
            report.endpoint,
            report.friction_type,
            report.summary,
            report.workaround.as_deref().unwrap_or("not provided"),
            report.suggested_fix.as_deref().unwrap_or("not provided"),
            source_context
                .task_summary
                .as_deref()
                .unwrap_or("not provided"),
        ),
        MAX_MEMORY_CONTENT_CHARS,
    );

    MementoRememberRequest {
        content,
        topic: "api-friction".to_string(),
        kind: "error".to_string(),
        keywords: report.keywords.clone(),
        source: (!source.is_empty()).then_some(source),
        workspace: Some(repo_workspace),
        agent_id: Some("default".to_string()),
        case_id: Some(build_fingerprint(&report.endpoint, &report.friction_type)),
        goal: Some(format!("Reduce API friction for {}", report.endpoint)),
        outcome: Some("observed".to_string()),
        phase: Some("runtime".to_string()),
        resolution_status: Some("open".to_string()),
        assertion_status: Some("reported".to_string()),
        context_summary: Some(report.summary.clone()),
        ..MementoRememberRequest::default()
    }
}

fn memory_backend_for_friction(
    memory_settings: &ResolvedMemorySettings,
) -> Option<ResolvedMemorySettings> {
    if memory_settings.backend == MemoryBackendKind::Memento {
        return Some(memory_settings.clone());
    }
    let resolved = resolve_memory_settings(None, None);
    (resolved.backend == MemoryBackendKind::Memento).then_some(resolved)
}

async fn mark_event_memory_status_pg(
    pg_pool: &PgPool,
    event_id: &str,
    status: &str,
    error: Option<&str>,
) {
    let _ = sqlx::query(
        "UPDATE api_friction_events
             SET memory_status = $1, memory_error = $2
             WHERE id = $3",
    )
    .bind(status)
    .bind(error)
    .bind(event_id)
    .execute(pg_pool)
    .await;
}
