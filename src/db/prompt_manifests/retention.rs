use std::sync::OnceLock;

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::config::PromptManifestRetentionConfig;

static PROMPT_MANIFEST_RETENTION_CONFIG: OnceLock<PromptManifestRetentionConfig> = OnceLock::new();

pub const PROMPT_MANIFEST_RETENTION_CONFIG_APPLIED_AT: &str = "boot";
pub const PROMPT_MANIFEST_RETENTION_CONFIG_SOURCE: &str = "agentdesk.yaml boot snapshot";

pub fn install_retention_config(config: PromptManifestRetentionConfig) {
    let _ = PROMPT_MANIFEST_RETENTION_CONFIG.set(config);
}

pub(super) fn current_retention_config() -> Option<&'static PromptManifestRetentionConfig> {
    PROMPT_MANIFEST_RETENTION_CONFIG.get()
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptManifestRetentionReport {
    pub dry_run: bool,
    pub trimmed_full_content: i64,
    #[serde(default)]
    pub deleted_manifests: i64,
    pub horizon_at: Option<DateTime<Utc>>,
}

macro_rules! expired_manifest_batch {
    () => {
        "WITH expired AS (
             SELECT m.id FROM prompt_manifests m
             WHERE m.created_at < NOW() - INTERVAL '90 days'
               AND NOT EXISTS (SELECT 1 FROM prompt_manifest_layers l
                               WHERE l.manifest_id = m.id AND l.full_content IS NOT NULL)
             ORDER BY m.created_at, m.id LIMIT 1000"
    };
}

pub async fn apply_retention_policy(
    pool: &PgPool,
    config: &PromptManifestRetentionConfig,
    dry_run: bool,
) -> Result<PromptManifestRetentionReport> {
    let mut report = PromptManifestRetentionReport {
        dry_run,
        ..Default::default()
    };
    if !config.enabled || config.full_content_days == 0 {
        return Ok(report);
    }
    let horizon = horizon_for(config);
    report.horizon_at = Some(horizon);

    (report.trimmed_full_content, report.deleted_manifests) = if dry_run {
        sqlx::query_as(concat!(
            expired_manifest_batch!(),
            ") SELECT COUNT(*), (SELECT COUNT(*) FROM expired)
               FROM prompt_manifest_layers l JOIN prompt_manifests m ON m.id = l.manifest_id
               WHERE l.full_content IS NOT NULL AND m.created_at < $1"
        ))
    } else {
        sqlx::query_as(concat!(
            expired_manifest_batch!(),
            " FOR UPDATE OF m SKIP LOCKED), trimmed AS (
                 UPDATE prompt_manifest_layers l SET full_content = NULL, is_truncated = TRUE
                 FROM prompt_manifests m WHERE m.id = l.manifest_id
                   AND l.full_content IS NOT NULL AND m.created_at < $1
                 RETURNING 1
             ), deleted AS (
                 DELETE FROM prompt_manifests m USING expired WHERE m.id = expired.id
                 RETURNING 1
             ) SELECT (SELECT COUNT(*) FROM trimmed), (SELECT COUNT(*) FROM deleted)"
        ))
    }
    .bind(horizon)
    .fetch_one(pool)
    .await?;
    Ok(report)
}

pub(super) fn horizon_for(config: &PromptManifestRetentionConfig) -> DateTime<Utc> {
    let days = i64::from(config.full_content_days);
    Utc::now() - chrono::Duration::days(days)
}
