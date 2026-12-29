use sqlx::PgPool;

use super::rate_limit_sync;

pub(super) async fn upsert_rate_limit_cache_entry(
    pg_pool: &PgPool,
    provider: &str,
    profile_id: &str,
    data: &str,
    fetched_at: i64,
) {
    let profile_id = if profile_id.trim().is_empty() {
        "default"
    } else {
        profile_id
    };
    crate::services::turn_summary_line::quota::publish(provider, profile_id, data, fetched_at);
    if let Err(error) = sqlx::query(
        "INSERT INTO rate_limit_cache (provider, profile_id, data, fetched_at)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (provider, profile_id)
         DO UPDATE SET data = EXCLUDED.data, fetched_at = EXCLUDED.fetched_at",
    )
    .bind(provider)
    .bind(profile_id)
    .bind(data)
    .bind(fetched_at)
    .execute(pg_pool)
    .await
    {
        tracing::warn!(
            "[rate-limit-sync] failed to upsert rate_limit_cache row for {provider}: {error}"
        );
    }
}

pub(super) async fn sync_named_profile_rate_limits(pg_pool: &PgPool) {
    let catalog = crate::services::provider_auth_profile::queries::provider_auth_catalog();
    let now = chrono::Utc::now().timestamp();
    let accounts = crate::services::chat::org_schema::refresh_project_accounts().await;
    for (profile_id, def) in &catalog {
        if let Some(alias) = &def.cswap_account {
            if let Some((_, at, buckets)) =
                accounts.as_ref().and_then(|a| a.project_usage(alias).ok())
            {
                cache_named_profile_result(pg_pool, "claude", profile_id, Ok(buckets), at).await;
            }
            continue;
        }
        let Ok(provider) = crate::services::provider_auth_profile::intern_provider(&def.provider)
        else {
            continue;
        };
        if profile_id == crate::domain::provider_auth_profile::DEFAULT_PROFILE_ID {
            continue;
        }
        let Ok(overlay) = crate::services::provider_auth_profile::resolve(
            provider.clone(),
            Some(profile_id),
            None,
            &catalog,
        ) else {
            continue;
        };
        let Some(home) = overlay.home.as_ref() else {
            continue;
        };
        let result = match provider {
            crate::domain::provider::ProviderKind::Claude => {
                crate::services::provider_auth::claude_oauth_token_from_home(home)
                    .ok_or_else(|| anyhow::anyhow!("no claude overlay token"))
            }
            crate::domain::provider::ProviderKind::Codex => {
                crate::services::provider_auth::codex_access_token_from_home(home)
                    .ok_or_else(|| anyhow::anyhow!("no codex overlay token"))
            }
            _ => continue,
        };
        let token = match result {
            Ok(token) => token,
            Err(error) => {
                tracing::debug!("[rate-limit-sync] skip profile {profile_id}: {error}");
                continue;
            }
        };
        let buckets = match provider {
            crate::domain::provider::ProviderKind::Claude => {
                rate_limit_sync::fetch_claude_oauth_usage(&token).await
            }
            crate::domain::provider::ProviderKind::Codex => {
                rate_limit_sync::fetch_codex_oauth_usage(&token).await
            }
            _ => continue,
        };
        cache_named_profile_result(pg_pool, provider.as_str(), profile_id, buckets, now).await;
    }
}

pub(super) async fn cache_named_profile_result(
    pg_pool: &PgPool,
    provider: &str,
    profile_id: &str,
    buckets: anyhow::Result<Vec<serde_json::Value>>,
    now: i64,
) {
    match buckets {
        Ok(buckets) => {
            let data = serde_json::json!({ "buckets": buckets }).to_string();
            upsert_rate_limit_cache_entry(pg_pool, provider, profile_id, &data, now).await;
        }
        Err(error) => {
            tracing::warn!(
                "[rate-limit-sync] {provider} profile {profile_id} fetch failed: {error}"
            );
        }
    }
}
