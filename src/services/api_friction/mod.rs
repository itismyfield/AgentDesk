mod issues;

use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::collections::BTreeSet;

use self::issues::DEFAULT_API_FRICTION_REPO;
pub use self::issues::process_api_friction_patterns;

pub const EXECUTION_HEADER: &str = "x-agentdesk-execution-nonce";

pub struct ApiFrictionRecordContext<'a> {
    pub channel_id: u64,
    pub session_key: Option<&'a str>,
    pub agent_id: &'a str,
    pub provider: &'a str,
    pub turn_id: &'a str,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ApiFrictionReport {
    endpoint: String,
    friction_type: String,
    summary: String,
    workaround: Option<String>,
    suggested_fix: Option<String>,
}

impl ApiFrictionReport {
    pub fn validate(mut self) -> Result<Self, String> {
        for (name, field, limit) in [
            ("endpoint", &mut self.endpoint, 240),
            ("friction_type", &mut self.friction_type, 80),
            ("summary", &mut self.summary, 240),
        ] {
            *field = clean_text_field(field, limit);
            if field.is_empty() {
                return Err(format!("{name} is required"));
            }
        }
        for field in [&mut self.workaround, &mut self.suggested_fix] {
            *field = field
                .as_ref()
                .map(|value| clean_text_field(value, 240))
                .filter(|value| !value.is_empty());
        }
        Ok(self)
    }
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

pub async fn store_api_friction_report(
    pool: &PgPool,
    context: &ApiFrictionRecordContext<'_>,
    report: &ApiFrictionReport,
) -> Result<bool, sqlx::Error> {
    let keywords: BTreeSet<_> = [&report.endpoint, &report.friction_type]
        .into_iter()
        .chain(&report.workaround)
        .map(|value| clean_text_field(value, 80))
        .collect();
    let fingerprint = build_fingerprint(&report.endpoint, &report.friction_type);
    let event_id = format!(
        "{}:{}",
        context.turn_id,
        blake3::hash(fingerprint.as_bytes())
    );
    sqlx::query(
        "WITH inserted AS (INSERT INTO api_friction_events (
                id, fingerprint, endpoint, friction_type, summary, workaround, suggested_fix,
                keywords_json, payload_json, session_key, channel_id, provider,
                repo_id, agent_id, memory_status
             ) VALUES (
                $1, $2, $3, $4, $5, $6, $7,
                $8, $9, $10, $11, $12,
                $13, $14, 'skipped_backend'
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
    .bind(sqlx::types::Json(keywords))
    .bind(sqlx::types::Json(report))
    .bind(context.session_key)
    .bind(context.channel_id.to_string())
    .bind(context.provider)
    .bind(DEFAULT_API_FRICTION_REPO)
    .bind(context.agent_id)
    .fetch_optional(pool)
    .await
    .map(|row| row.is_some())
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
