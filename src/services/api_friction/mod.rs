mod issues;

use serde::Serialize;
use sqlx::{PgConnection, PgPool};
use std::collections::BTreeSet;

use crate::db::session_transcripts::{SessionTranscriptEvent, SessionTranscriptEventKind};

use self::issues::DEFAULT_API_FRICTION_REPO;
pub use self::issues::process_api_friction_patterns;

#[derive(Clone, Debug)]
pub struct ApiFrictionRecordContext<'a> {
    pub channel_id: u64,
    pub session_key: Option<&'a str>,
    pub provider: &'a str,
    pub turn_id: &'a str,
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

pub fn extract_turn_reports(
    body: &str,
    events: &[SessionTranscriptEvent],
) -> ApiFrictionExtraction {
    let mut found = extract_api_friction_reports(body);
    for event in events.iter().filter(|event| {
        event.kind == SessionTranscriptEventKind::Assistant
            && !event.is_error
            && event.content.contains("API_FRICTION:")
    }) {
        let extra = extract_api_friction_reports(&event.content);
        for report in extra.reports {
            if !found.reports.contains(&report) {
                found.reports.push(report);
            }
        }
        for error in extra.parse_errors {
            if !found.parse_errors.contains(&error) {
                found.parse_errors.push(error);
            }
        }
    }
    found
}

pub async fn capture_api_friction_reports(
    pool: Option<&PgPool>,
    context: &ApiFrictionRecordContext<'_>,
    extraction: &ApiFrictionExtraction,
) -> Result<(), String> {
    if extraction.reports.is_empty() && extraction.parse_errors.is_empty() {
        return Ok(());
    }
    let pool = pool.ok_or(
        "postgres pool is required for API friction capture; sqlite fallback is unavailable",
    )?;
    let mut tx = pool
        .begin()
        .await
        .map_err(|err| format!("begin api_friction transaction: {err}"))?;
    store_api_friction_reports(&mut tx, context, extraction).await?;
    tx.commit()
        .await
        .map_err(|err| format!("commit api_friction transaction: {err}"))?;
    Ok(())
}

pub async fn store_api_friction_reports(
    conn: &mut PgConnection,
    context: &ApiFrictionRecordContext<'_>,
    extraction: &ApiFrictionExtraction,
) -> Result<(), String> {
    for error in &extraction.parse_errors {
        tracing::warn!(provider = context.provider, %error, "invalid API friction marker");
    }
    for report in &extraction.reports {
        let fingerprint = build_fingerprint(&report.endpoint, &report.friction_type);
        let event_id = format!(
            "{}:{}",
            context.turn_id,
            blake3::hash(fingerprint.as_bytes())
        );
        sqlx::query(
            "WITH inserted AS (INSERT INTO api_friction_events (
                id, fingerprint, endpoint, friction_type, summary, workaround, suggested_fix,
                docs_category, keywords_json, payload_json, session_key, channel_id, provider,
                repo_id, agent_id, memory_status
             ) VALUES (
                $1, $2, $3, $4, $5, $6, $7,
                $8, $9, $10, $11, $12, $13,
                $14, (SELECT agent_id FROM sessions WHERE session_key = $11), 'skipped_backend'
             ) ON CONFLICT (id) DO NOTHING RETURNING id)
             SELECT pg_notify('adk_api_friction', '') FROM inserted",
        )
        .bind(&event_id)
        .bind(fingerprint)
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
        .execute(&mut *conn)
        .await
        .map_err(|err| format!("insert api_friction_events: {err}"))?;
    }
    Ok(())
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
