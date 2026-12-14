//! Account-specific provider usage synchronization and cache writes.

use crate::services::provider_usage::quota_sources::{DirectSource, direct_has_measurement};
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

pub(super) struct DirectFetch<'a> {
    provider: &'a str,
    profile: &'a str,
    version: i64,
    started_at: i64,
}

impl<'a> DirectFetch<'a> {
    pub(super) async fn begin(
        pool: &PgPool,
        provider: &'a str,
        profile: &'a str,
    ) -> Result<Option<Self>, sqlx::Error> {
        let started_at = chrono::Utc::now().timestamp();
        let current: Option<(i64, bool)> = sqlx::query_as(
            "SELECT quota_binding_version, quota_binding_verified FROM rate_limit_cache
             WHERE provider = $1 AND profile_id = $2",
        )
        .bind(provider)
        .bind(profile)
        .fetch_optional(pool)
        .await?;
        let (version, verified) = current.unwrap_or_default();
        Ok((!verified).then_some(Self {
            provider,
            profile,
            version,
            started_at,
        }))
    }

    pub(super) async fn commit(
        self,
        pool: &PgPool,
        source: DirectSource,
        data: &str,
    ) -> Result<bool, sqlx::Error> {
        if !serde_json::from_str::<serde_json::Value>(data)
            .is_ok_and(|payload| direct_has_measurement(&payload))
        {
            return Ok(false);
        }
        let written = sqlx::query(
            "INSERT INTO rate_limit_cache
                 (provider, profile_id, data, fetched_at, direct_binding_version, direct_source)
             SELECT $1, $2, $3, $4, $5, $6
             WHERE $5 = 0 OR EXISTS (SELECT 1 FROM rate_limit_cache WHERE provider = $1 AND profile_id = $2)
             ON CONFLICT (provider, profile_id) DO UPDATE SET
                data = EXCLUDED.data, fetched_at = EXCLUDED.fetched_at,
                direct_binding_version = EXCLUDED.direct_binding_version, direct_source = EXCLUDED.direct_source
             WHERE NOT rate_limit_cache.quota_binding_verified
               AND rate_limit_cache.quota_binding_version = EXCLUDED.direct_binding_version
               AND (rate_limit_cache.fetched_at IS NULL
                 OR rate_limit_cache.direct_binding_version <> EXCLUDED.direct_binding_version
                 OR rate_limit_cache.fetched_at < EXCLUDED.fetched_at)",
        )
        .bind(self.provider)
        .bind(self.profile)
        .bind(data)
        .bind(self.started_at)
        .bind(self.version)
        .bind(source.as_str())
        .execute(pool)
        .await?
        .rows_affected() > 0;
        if written {
            crate::services::turn_summary_line::quota::publish(
                self.provider,
                self.profile,
                data,
                self.started_at,
            );
        }
        Ok(written)
    }
}

pub(super) async fn invalidate_usage_binding(
    pool: Option<&PgPool>,
    provider: &str,
    profile: &str,
) -> Result<(), sqlx::Error> {
    let result = if let Some(pool) = pool {
        sqlx::query(
            "INSERT INTO rate_limit_cache (provider, profile_id, quota_binding_version)
             VALUES ($1, $2, 1)
             ON CONFLICT (provider, profile_id) DO UPDATE SET
                 quota_binding_version = rate_limit_cache.quota_binding_version + 1,
                 quota_binding_verified = FALSE, tracker_available = FALSE",
        )
        .bind(provider)
        .bind(profile)
        .execute(pool)
        .await
        .map(|_| ())
    } else {
        Ok(())
    };
    crate::services::provider_usage::snapshots::invalidate_profile_pressure(provider, profile);
    result
}

pub(super) async fn publish_shared_codex_quotas(pg_pool: &PgPool) -> Result<(), sqlx::Error> {
    let rows: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT profile_id, data, fetched_at FROM rate_limit_cache
         WHERE provider = 'codex' AND data IS NOT NULL AND fetched_at IS NOT NULL
           AND direct_binding_version = quota_binding_version",
    )
    .fetch_all(pg_pool)
    .await?;
    for (profile_id, data, fetched_at) in rows {
        crate::services::turn_summary_line::quota::publish("codex", &profile_id, &data, fetched_at);
    }
    Ok(())
}

pub(super) async fn sync_named_profile_rate_limits(pg_pool: &PgPool) {
    let catalog = crate::services::provider_auth_profile::queries::provider_auth_catalog();
    for (profile_id, def) in catalog {
        let Ok(provider) = crate::services::provider_auth_profile::intern_provider(&def.provider)
        else {
            continue;
        };
        if profile_id == crate::domain::provider_auth_profile::DEFAULT_PROFILE_ID {
            continue;
        }
        let ticket = match DirectFetch::begin(pg_pool, provider.as_str(), &profile_id).await {
            Ok(Some(ticket)) => ticket,
            Ok(None) => continue,
            Err(_) => {
                tracing::warn!("[rate-limit-sync] cannot read named quota binding");
                continue;
            }
        };
        let Ok(overlay) = crate::services::provider_auth_profile::resolve(
            provider.clone(),
            Some(&profile_id),
            None,
            &crate::services::provider_auth_profile::queries::provider_auth_catalog(),
        ) else {
            continue;
        };
        let Some(home) = overlay.home.as_ref() else {
            continue;
        };
        let result = match provider {
            crate::services::provider::ProviderKind::Claude => {
                crate::services::provider_auth::claude_oauth_token_from_home(home)
                    .ok_or_else(|| anyhow::anyhow!("no claude overlay token"))
            }
            crate::services::provider::ProviderKind::Codex => {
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
            crate::services::provider::ProviderKind::Claude => {
                rate_limit_sync::fetch_claude_oauth_usage(&token).await
            }
            crate::services::provider::ProviderKind::Codex => {
                rate_limit_sync::fetch_codex_oauth_usage(&token).await
            }
            _ => continue,
        };
        match buckets {
            Ok(buckets) => {
                let data = serde_json::json!({ "buckets": buckets }).to_string();
                if ticket
                    .commit(pg_pool, DirectSource::DirectSubscription, &data)
                    .await
                    .is_err()
                {
                    tracing::warn!("[rate-limit-sync] failed to record named quota");
                }
            }
            Err(error) => {
                tracing::warn!(
                    "[rate-limit-sync] {provider} profile {profile_id} fetch failed: {error}",
                    provider = provider.as_str()
                );
            }
        }
    }
}
