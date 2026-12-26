use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};

pub async fn store_external_usage_pg(
    pool: &PgPool,
    provider: &str,
    profile_id: &str,
    data: Option<Value>,
    captured_at_millis: Option<i64>,
    observed_at_millis: i64,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        "INSERT INTO rate_limit_cache_external
           (provider, profile_id, data, captured_at_millis, observed_at_millis, available)
         VALUES ($1, $2, $3::JSONB, $4, $5, $3::JSONB IS NOT NULL)
         ON CONFLICT (provider, profile_id)
         DO UPDATE SET data = COALESCE(EXCLUDED.data, rate_limit_cache_external.data),
                       captured_at_millis = COALESCE(EXCLUDED.captured_at_millis, rate_limit_cache_external.captured_at_millis),
                       observed_at_millis = EXCLUDED.observed_at_millis,
                       available = EXCLUDED.available
         WHERE EXCLUDED.observed_at_millis > rate_limit_cache_external.observed_at_millis
           AND (NOT EXCLUDED.available OR rate_limit_cache_external.captured_at_millis IS NULL
                OR EXCLUDED.captured_at_millis > rate_limit_cache_external.captured_at_millis
                OR (EXCLUDED.captured_at_millis = rate_limit_cache_external.captured_at_millis
                    AND EXCLUDED.data = rate_limit_cache_external.data)
                OR EXCLUDED.data->>'source_profile_id' IS DISTINCT FROM rate_limit_cache_external.data->>'source_profile_id')",
    )
    .bind(provider)
    .bind(profile_id)
    .bind(data)
    .bind(captured_at_millis)
    .bind(observed_at_millis)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() != 0)
}

#[cfg(feature = "dashboard-ts")]
#[derive(ts_rs::TS)]
pub struct RateLimitBucket {
    pub name: String,
    pub limit: f64,
    pub used: Option<f64>,
    pub remaining: Option<f64>,
    pub reset: Option<f64>,
    #[ts(optional = nullable)]
    pub utilization: Option<f64>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct RateLimitProviderPayload {
    pub provider: String,
    pub profile_id: String,
    pub source_profile_id: Option<String>,
    #[cfg_attr(feature = "dashboard-ts", ts(as = "Vec<RateLimitBucket>"))]
    pub buckets: Vec<Value>,
    pub fetched_at: i64,
    pub stale: bool,
    pub source: String,
    pub stale_sec: i32,
    pub captured_at_millis: Option<i64>,
    pub available: bool,
    pub unsupported: bool,
    pub reason: Option<String>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct RateLimitsResponse {
    #[cfg_attr(feature = "dashboard-ts", ts(as = "Vec<RateLimitProviderPayload>"))]
    pub providers: Vec<Value>,
}

pub async fn rate_limits_pg(pool: &PgPool, now: i64) -> RateLimitsResponse {
    RateLimitsResponse {
        providers: build_rate_limit_provider_payloads_pg(pool, now).await,
    }
}

pub async fn build_rate_limit_provider_payloads_pg(pool: &PgPool, now: i64) -> Vec<Value> {
    let stale_sec = crate::services::provider_usage::policy::effective_stale_sec_pg(pool)
        .await
        .unwrap_or_else(crate::services::provider_usage::policy::stale_sec);

    let rows = sqlx::query(
        "SELECT provider, profile_id, data, fetched_at, source, stale_sec, captured_at_millis, available, stale
         FROM rate_limit_cache_at($1, $2)",
    )
    .bind(now.saturating_mul(1000))
    .bind(stale_sec)
    .fetch_all(pool)
    .await;
    provider_payloads(rows.unwrap_or_default())
}

pub(crate) async fn build_rate_limit_pressure_payloads_pg(pool: &PgPool) -> Vec<Value> {
    let rows = sqlx::query(
        "SELECT provider, profile_id, data, fetched_at, source, stale_sec, captured_at_millis, available,
                FALSE AS stale
         FROM rate_limit_cache_sources",
    )
    .fetch_all(pool)
    .await;
    provider_payloads(rows.unwrap_or_default())
}

fn provider_payloads(rows: Vec<sqlx::postgres::PgRow>) -> Vec<Value> {
    let mut providers = Vec::new();

    for row in rows {
        let provider = match row.try_get::<String, _>("provider") {
            Ok(provider) if crate::domain::provider::retired_provider_id(&provider).is_none() => {
                provider
            }
            _ => continue,
        };
        let data = match row.try_get::<String, _>("data") {
            Ok(data) => data,
            Err(_) => continue,
        };
        let fetched_at = match row.try_get::<i64, _>("fetched_at") {
            Ok(fetched_at) => fetched_at,
            Err(_) => continue,
        };
        let profile_id =
            normalize_profile_id(row.try_get::<String, _>("profile_id").ok().as_deref());

        let parsed: Value = match serde_json::from_str(&data) {
            Ok(parsed) => parsed,
            Err(_) => continue,
        };
        let buckets = parsed
            .get("buckets")
            .and_then(|value| value.as_array())
            .cloned()
            .unwrap_or_default();
        let unsupported = parsed
            .get("unsupported")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        let reason = parsed
            .get("reason")
            .and_then(|value| value.as_str())
            .map(str::to_string);
        let source_profile_id = parsed["source_profile_id"].as_str().map(str::to_string);

        providers.push(json!(RateLimitProviderPayload {
            provider,
            profile_id,
            source_profile_id,
            buckets,
            fetched_at,
            stale: row.get("stale"),
            source: row.get("source"),
            stale_sec: row.get("stale_sec"),
            captured_at_millis: row.get("captured_at_millis"),
            available: row.get("available"),
            unsupported,
            reason,
        }));
    }

    sort_provider_payloads(&mut providers);
    providers
}

pub(crate) fn normalize_profile_id(value: Option<&str>) -> String {
    match value.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => value.to_string(),
        None => "default".to_string(),
    }
}

fn sort_provider_payloads(providers: &mut [Value]) {
    providers.sort_by(|left, right| {
        provider_sort_key(
            left.get("provider")
                .and_then(|value| value.as_str())
                .unwrap_or_default(),
        )
        .cmp(&provider_sort_key(
            right
                .get("provider")
                .and_then(|value| value.as_str())
                .unwrap_or_default(),
        ))
        .then_with(|| profile_sort_key(left).cmp(&profile_sort_key(right)))
    });
}

fn profile_sort_key(entry: &Value) -> (u8, String) {
    let profile_id = normalize_profile_id(entry.get("profile_id").and_then(Value::as_str));
    if profile_id == "default" {
        (0, profile_id)
    } else {
        (1, profile_id)
    }
}

fn provider_sort_key(provider: &str) -> u8 {
    match provider.to_lowercase().as_str() {
        "claude" => 0,
        "codex" => 1,
        _ => 9,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn effective_rate_limit_source_selects_per_account_and_falls_back_at_deadline_pg() {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        sqlx::query(
            "INSERT INTO rate_limit_cache (provider, profile_id, fetched_at, data)
             VALUES ('claude', 'default', 2599, $1), ('claude', 'work', 2599, $2),
                    ('antigravity', 'default', 2599, $1)
             ON CONFLICT (provider, profile_id)
             DO UPDATE SET data = EXCLUDED.data, fetched_at = EXCLUDED.fetched_at",
        )
        .bind(r#"{"buckets":[{"limit":100,"used":12}]}"#)
        .bind(r#"{"buckets":[{"limit":100,"used":100}]}"#)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO rate_limit_cache_external
                (provider, profile_id, captured_at_millis, data, observed_at_millis, available)
             VALUES ('claude', 'default', 1000000, $1::TEXT::JSONB, 1000000, TRUE),
                    ('codex', 'default', 1000000, $1::TEXT::JSONB, 1000000, TRUE),
                    ('claude', 'work', 2599001, $2::TEXT::JSONB, 2599001, TRUE),
                    ('claude', 'unknown', NULL, NULL, 1000000, FALSE)",
        )
        .bind(r#"{"buckets":[{"limit":100,"used":100,"utilization":100}]}"#)
        .bind(r#"{"buckets":[{"limit":100,"used":100,"utilization":100,"reset":2700}]}"#)
        .execute(&pool)
        .await
        .unwrap();

        for (now, source) in [(2569, "direct"), (2598, "external")] {
            let rows = build_rate_limit_provider_payloads_pg(&pool, now).await;
            assert_eq!(rows[1]["source"], source);
        }
        let rows = build_rate_limit_provider_payloads_pg(&pool, 2799).await;
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0]["source"], "external");
        assert_eq!(rows[0]["buckets"][0]["used"], 100);
        assert_eq!(rows[0]["stale"], false);
        assert_eq!(rows[1]["profile_id"], "work");
        assert_eq!(rows[1]["source"], "direct");
        assert_eq!(rows[2]["provider"], "codex");
        assert_eq!(rows[2]["source"], "external");
        assert_eq!(rows[3]["provider"], "antigravity");
        assert_eq!(rows[3]["source"], "direct");

        sqlx::query(
            "UPDATE rate_limit_cache_external
             SET available = FALSE, observed_at_millis = 2799000
             WHERE provider = 'claude' AND profile_id = 'default'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let rows = build_rate_limit_provider_payloads_pg(&pool, 2799).await;
        assert_eq!(rows[0]["source"], "direct");

        sqlx::query(
            "UPDATE rate_limit_cache_external
             SET available = TRUE, observed_at_millis = 2799001
             WHERE provider = 'claude' AND profile_id = 'default'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let rows = build_rate_limit_provider_payloads_pg(&pool, 2799).await;
        assert_eq!(rows[0]["source"], "external");
        assert_eq!(rows[0]["captured_at_millis"], 1000000);

        let rows = build_rate_limit_provider_payloads_pg(&pool, 2800).await;
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0]["source"], "direct");
        assert_eq!(rows[0]["buckets"][0]["used"], 12);
        assert_eq!(rows[0]["stale"], false);
        assert_eq!(rows[2]["source"], "external");
        assert_eq!(rows[2]["stale"], true);
        db.drop().await;
    }

    #[test]
    fn sort_provider_payloads_uses_stable_dashboard_order() {
        let mut providers = vec![
            json!({"provider": "other"}),
            json!({"provider": "codex"}),
            json!({"provider": "claude"}),
        ];

        sort_provider_payloads(&mut providers);

        let order = providers
            .iter()
            .map(|entry| entry["provider"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(order, vec!["claude", "codex", "other"]);
    }

    #[test]
    fn test_011_missing_profile_id_reads_as_default() {
        assert_eq!(normalize_profile_id(None), "default");
        assert_eq!(normalize_profile_id(Some("")), "default");
        assert_eq!(normalize_profile_id(Some("  ")), "default");
        assert_eq!(normalize_profile_id(Some("work")), "work");
        let mut providers = vec![
            json!({"provider": "claude", "profile_id": "work"}),
            json!({"provider": "claude", "profile_id": "default"}),
        ];
        sort_provider_payloads(&mut providers);
        assert_eq!(providers[0]["profile_id"], "default");
        assert_eq!(providers[1]["profile_id"], "work");
    }
}
