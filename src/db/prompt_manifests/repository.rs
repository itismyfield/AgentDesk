use anyhow::Result;
use sqlx::PgPool;

use super::model::{PromptManifest, PromptManifestLayer, required};
use super::retention::current_retention_caps;
use crate::db::normalized_opt;

pub async fn save_prompt_manifest(
    pg_pool: Option<&PgPool>,
    manifest: &PromptManifest,
) -> Result<Option<i64>> {
    let Some(pool) = pg_pool else {
        return Ok(None);
    };
    let turn_id = required("turn_id", &manifest.turn_id)?;
    let channel_id = required("channel_id", &manifest.channel_id)?;

    let mut tx = pool.begin().await?;
    let (_, total_input_tokens_est, layer_count) = manifest.enabled_totals();

    let manifest_id: i64 = sqlx::query_scalar(
        "INSERT INTO prompt_manifests (
            turn_id,
            channel_id,
            profile,
            total_input_bytes,
            total_input_tokens_est,
            layer_count
         ) VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (turn_id) DO UPDATE SET
            created_at = NOW(),
            channel_id = EXCLUDED.channel_id,
            profile = EXCLUDED.profile,
            total_input_bytes = EXCLUDED.total_input_bytes,
            total_input_tokens_est = EXCLUDED.total_input_tokens_est,
            layer_count = EXCLUDED.layer_count
         RETURNING id",
    )
    .bind(turn_id)
    .bind(channel_id)
    .bind(normalized_opt(manifest.profile.as_deref()))
    .bind(manifest.total_input_bytes.max(0))
    .bind(total_input_tokens_est)
    .bind(layer_count)
    .fetch_one(&mut *tx)
    .await?;

    sqlx::query("DELETE FROM prompt_manifest_layers WHERE manifest_id = $1")
        .bind(manifest_id)
        .execute(&mut *tx)
        .await?;

    let (adk_cap, user_cap) = current_retention_caps();
    for layer in &manifest.layers {
        let layer_name = required("layer_name", &layer.layer_name)?;
        let mut full_content = layer.full_content.clone();
        let mut redacted_preview = layer.redacted_preview.clone();
        let cap = match layer.content_visibility {
            super::PromptContentVisibility::AdkProvided => adk_cap,
            super::PromptContentVisibility::UserDerived => user_cap,
        };
        let truncated =
            layer
                .content_visibility
                .apply_retention(cap, &mut full_content, &mut redacted_preview);

        sqlx::query(
            "INSERT INTO prompt_manifest_layers (
                manifest_id,
                layer_name,
                enabled,
                source,
                reason,
                chars,
                tokens_est,
                content_sha256,
                content_visibility,
                full_content,
                redacted_preview,
                is_truncated,
                original_bytes
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
        )
        .bind(manifest_id)
        .bind(layer_name)
        .bind(layer.enabled)
        .bind(normalized_opt(layer.source.as_deref()))
        .bind(normalized_opt(layer.reason.as_deref()))
        .bind(layer.chars)
        .bind(layer.tokens_est)
        .bind(&layer.content_sha256)
        .bind(layer.content_visibility.as_str())
        .bind(full_content.as_deref())
        .bind(redacted_preview.as_deref())
        .bind(layer.is_truncated || truncated)
        .bind(layer.original_bytes)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(Some(manifest_id))
}

pub fn spawn_save_prompt_manifest(pg_pool: Option<PgPool>, manifest: PromptManifest) {
    let Some(pool) = pg_pool else {
        return;
    };
    tokio::spawn(async move {
        if let Err(error) = save_prompt_manifest(Some(&pool), &manifest).await {
            tracing::warn!("[prompt-manifest] save failed: {error}");
        }
    });
}

pub async fn fetch_prompt_manifest(
    pg_pool: Option<&PgPool>,
    turn_id: &str,
) -> Result<Option<PromptManifest>> {
    let Some(pool) = pg_pool else {
        return Ok(None);
    };
    let turn_id = turn_id.trim();
    if turn_id.is_empty() {
        return Ok(None);
    }

    let manifest = sqlx::query_as::<_, PromptManifest>(
        "SELECT
            id,
            created_at,
            turn_id,
            channel_id,
            profile,
            total_input_bytes,
            total_input_tokens_est,
            layer_count
         FROM prompt_manifests
         WHERE turn_id = $1
         ORDER BY created_at DESC, id DESC
         LIMIT 1",
    )
    .bind(turn_id)
    .fetch_optional(pool)
    .await?;

    let Some(mut manifest) = manifest else {
        return Ok(None);
    };
    if let Some(manifest_id) = manifest.id {
        manifest.layers = fetch_prompt_manifest_layers_pg(pool, manifest_id).await?;
    }
    Ok(Some(manifest))
}

async fn fetch_prompt_manifest_layers_pg(
    pool: &PgPool,
    manifest_id: i64,
) -> Result<Vec<PromptManifestLayer>> {
    Ok(sqlx::query_as(
        "SELECT
            id,
            manifest_id,
            layer_name,
            enabled,
            source,
            reason,
            chars,
            tokens_est,
            content_sha256,
            content_visibility,
            full_content,
            redacted_preview,
            is_truncated,
            original_bytes
         FROM prompt_manifest_layers
         WHERE manifest_id = $1
         ORDER BY id ASC",
    )
    .bind(manifest_id)
    .fetch_all(pool)
    .await?)
}
