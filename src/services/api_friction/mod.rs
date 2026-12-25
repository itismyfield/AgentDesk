mod issues;

use serde::Serialize;
use sqlx::{PgConnection, PgPool};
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
    pub provider: &'a str,
    pub turn_id: Option<&'a str>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApiFrictionRecordResult {
    pub memory_errors: Vec<String>,
    pub token_usage: TokenUsage,
}

pub struct PendingFrictionMemory {
    event_id: String,
    request: MementoRememberRequest,
}

pub async fn remember_api_friction(
    pool: &PgPool,
    memory_settings: &ResolvedMemorySettings,
    pending: Vec<PendingFrictionMemory>,
) -> ApiFrictionRecordResult {
    let mut result = ApiFrictionRecordResult::default();
    let backend = memory_backend_for_friction(memory_settings).map(MementoBackend::new);
    for PendingFrictionMemory { event_id, request } in pending {
        let Some(backend) = backend.as_ref() else {
            let reason = "memento backend is not active for API friction";
            mark_event_memory_status_pg(pool, &event_id, "skipped_backend", Some(reason)).await;
            continue;
        };
        match backend.remember(request).await {
            Ok(token_usage) => {
                result.token_usage.saturating_add_assign(token_usage);
                mark_event_memory_status_pg(pool, &event_id, "stored", None).await;
            }
            Err(error) => {
                mark_event_memory_status_pg(pool, &event_id, "failed", Some(&error)).await;
                result.memory_errors.push(error);
            }
        }
    }
    result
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
    let words: Vec<_> = value
        .split(|ch: char| ch.is_whitespace() || ch == '\0')
        .filter(|word| !word.is_empty())
        .collect();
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
    task_summary: Option<String>,
    agent_id: Option<String>,
}

async fn load_source_context_pg(
    conn: &mut PgConnection,
    session_key: Option<&str>,
) -> Result<SourceContext, String> {
    let source = sqlx::query_as(
        "SELECT agent_id, session_info AS task_summary
             FROM sessions
             WHERE session_key = $1",
    )
    .bind(session_key)
    .fetch_optional(conn)
    .await
    .map_err(|err| format!("load sessions source context: {err}"))?;
    Ok(source.unwrap_or_default())
}

pub async fn capture_api_friction_reports(
    pool: Option<&PgPool>,
    context: &ApiFrictionRecordContext<'_>,
    reports: &[ApiFrictionReport],
) -> Result<Vec<PendingFrictionMemory>, String> {
    if reports.is_empty() {
        return Ok(Vec::new());
    }
    let pool = pool.ok_or(
        "postgres pool is required for API friction capture; sqlite fallback is unavailable",
    )?;
    let mut tx = pool
        .begin()
        .await
        .map_err(|err| format!("begin api_friction transaction: {err}"))?;
    let pending = store_api_friction_reports(&mut tx, context, reports).await?;
    tx.commit()
        .await
        .map_err(|err| format!("commit api_friction transaction: {err}"))?;
    Ok(pending)
}

pub async fn store_api_friction_reports(
    conn: &mut PgConnection,
    context: &ApiFrictionRecordContext<'_>,
    reports: &[ApiFrictionReport],
) -> Result<Vec<PendingFrictionMemory>, String> {
    if reports.is_empty() {
        return Ok(Vec::new());
    }
    let source = load_source_context_pg(&mut *conn, context.session_key).await?;
    let mut pending = Vec::with_capacity(reports.len());
    for (index, report) in reports.iter().enumerate() {
        let event_id = context.turn_id.map_or_else(
            || uuid::Uuid::new_v4().to_string(),
            |turn| format!("{turn}:{index}"),
        );
        let unremembered: bool = sqlx::query_scalar(
            "INSERT INTO api_friction_events (
                id, fingerprint, endpoint, friction_type, summary, workaround, suggested_fix,
                docs_category, keywords_json, payload_json, session_key, channel_id, provider,
                repo_id, task_summary, agent_id, memory_backend
             ) VALUES (
                $1, $2, $3, $4, $5, $6, $7,
                $8, $9, $10, $11, $12, $13,
                $14, $15, $16, $17
             ) ON CONFLICT (id) DO UPDATE SET id = EXCLUDED.id
             RETURNING memory_status = 'pending'",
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
        .bind(DEFAULT_API_FRICTION_REPO)
        .bind(&source.task_summary)
        .bind(&source.agent_id)
        .bind("memento")
        .fetch_one(&mut *conn)
        .await
        .map_err(|err| format!("insert api_friction_events: {err}"))?;
        if unremembered {
            pending.push(PendingFrictionMemory {
                event_id,
                request: build_memento_request(&source, report),
            });
        }
    }
    Ok(pending)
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
) -> MementoRememberRequest {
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
        workspace: Some("agentdesk".to_string()),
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
