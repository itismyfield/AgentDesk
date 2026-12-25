use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::config::PromptManifestRetentionConfig;

use super::retention::{
    PROMPT_MANIFEST_RETENTION_CONFIG_APPLIED_AT, PROMPT_MANIFEST_RETENTION_CONFIG_SOURCE,
    horizon_for,
};

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptManifestStorageStats {
    pub total_stored_bytes: i64,
    pub total_original_bytes: i64,
    pub truncated_count: i64,
    pub manifest_count: i64,
    pub layer_count: i64,
    pub oldest_full_content_at: Option<DateTime<Utc>>,
    pub retention_horizon_at: Option<DateTime<Utc>>,
    pub retention_days: u32,
    pub per_layer_max_bytes_adk_provided: u64,
    pub per_layer_max_bytes_user_derived: u64,
    pub enabled: bool,
    pub restart_required_for_config_changes: bool,
    pub config_applied_at: String,
    pub config_source: String,
    pub hot_reload: bool,
}

pub async fn manifest_storage_stats(
    pool: &PgPool,
    config: &PromptManifestRetentionConfig,
) -> Result<PromptManifestStorageStats> {
    let (
        total_stored_bytes,
        total_original_bytes,
        truncated_count,
        layer_count,
        manifest_count,
        oldest_full_content_at,
    ): (i64, i64, i64, i64, i64, Option<DateTime<Utc>>) = sqlx::query_as(
        "SELECT
            COALESCE(SUM(
                COALESCE(OCTET_LENGTH(full_content), 0)
              + COALESCE(OCTET_LENGTH(redacted_preview), 0)
            ), 0)::BIGINT AS total_stored_bytes,
            COALESCE(SUM(original_bytes), 0)::BIGINT AS total_original_bytes,
            COUNT(*) FILTER (WHERE is_truncated)::BIGINT AS truncated_count,
            COUNT(*)::BIGINT AS layer_count,
            (SELECT COUNT(*)::BIGINT FROM prompt_manifests) AS manifest_count,
            (SELECT MIN(m.created_at) FROM prompt_manifest_layers AS l
                JOIN prompt_manifests AS m ON m.id = l.manifest_id
               WHERE l.full_content IS NOT NULL) AS oldest_full_content_at
         FROM prompt_manifest_layers",
    )
    .fetch_one(pool)
    .await?;

    let retention_horizon_at = if config.enabled && config.full_content_days > 0 {
        Some(horizon_for(config))
    } else {
        None
    };

    Ok(PromptManifestStorageStats {
        total_stored_bytes,
        total_original_bytes,
        truncated_count,
        manifest_count,
        layer_count,
        oldest_full_content_at,
        retention_horizon_at,
        retention_days: config.full_content_days,
        per_layer_max_bytes_adk_provided: config.per_layer_max_bytes_adk_provided,
        per_layer_max_bytes_user_derived: config.per_layer_max_bytes_user_derived,
        enabled: config.enabled,
        restart_required_for_config_changes: true,
        config_applied_at: PROMPT_MANIFEST_RETENTION_CONFIG_APPLIED_AT.to_string(),
        config_source: PROMPT_MANIFEST_RETENTION_CONFIG_SOURCE.to_string(),
        hot_reload: false,
    })
}
