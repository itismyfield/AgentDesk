use std::sync::Arc;

use serde_json::json;

use super::{
    SettingsService,
    tests::{TestDatabase, upsert_test_kv},
};

#[tokio::test]
async fn startup_seed_reuses_the_existing_pg_connection() {
    let database = TestDatabase::create().await;
    let public = database.connect().await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(public.connect_options().as_ref().clone())
        .await
        .unwrap();
    let sentinel = r#"{"rateLimitWarningPct":99}"#;
    upsert_test_kv(&public, "runtime-config", sentinel).await;
    sqlx::query("CREATE TEMP TABLE kv_meta (LIKE public.kv_meta INCLUDING ALL)")
        .execute(&pool)
        .await
        .unwrap();
    upsert_test_kv(
        &pool,
        "runtime-config",
        r#"{"rateLimitWarningPct":7,"__runtimeConfigExplicitKeys":["rateLimitWarningPct"]}"#,
    )
    .await;
    upsert_test_kv(&pool, "rateLimitWarningPct", "legacy").await;
    sqlx::query("UPDATE kv_meta SET expires_at = NOW() WHERE key = 'runtime-config'")
        .execute(&pool)
        .await
        .unwrap();
    let mut config = crate::config::Config::default();
    config.runtime.rate_limit_warning_pct = Some(70);
    config.runtime.rate_limit_danger_pct = Some(90);
    super::seed_runtime_config_defaults_pg(&pool, &config)
        .await
        .unwrap();

    let (blob, no_expiry, mirrors, original): (String, bool, i64, String) = sqlx::query_as(
        "SELECT value, expires_at IS NULL,
                (SELECT count(*) FROM kv_meta WHERE key = 'rateLimitWarningPct'),
                (SELECT value FROM public.kv_meta WHERE key = 'runtime-config')
         FROM kv_meta WHERE key = 'runtime-config'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    pool.close().await;
    public.close().await;
    database.drop().await;

    let saved: serde_json::Value = serde_json::from_str(&blob).unwrap();
    assert_eq!(
        saved["__runtimeConfigExplicitKeys"],
        json!(["rateLimitWarningPct"])
    );
    assert_eq!(saved["rateLimitWarningPct"], 7);
    assert_eq!(
        (
            saved["rateLimitDangerPct"].as_u64(),
            no_expiry,
            mirrors,
            original.as_str()
        ),
        (Some(90), true, 0, sentinel)
    );
}

#[tokio::test]
async fn dashboard_v3_config_catalog_exposes_metadata_separately_from_values_pg() {
    let database = TestDatabase::create().await;
    let pool = database.connect().await;
    let mut config = crate::config::Config::default();
    config.server.auth_token = Some("catalog-test-secret".into());
    let service = SettingsService::new(Some(pool.clone()), Arc::new(config));
    upsert_test_kv(&pool, "server.auth_token", "catalog-test-secret").await;
    upsert_test_kv(
        &pool,
        "runtime-config",
        r#"{"rateLimitWarningPct":77,"legacyKey":"hidden-runtime-marker","rateLimitDangerPct":"hidden-runtime-marker","__runtimeConfigExplicitKeys":["rateLimitDangerPct","rateLimitWarningPct","legacyKey"]}"#,
    )
    .await;

    let config = serde_json::to_value(service.get_config_entries().await.unwrap()).unwrap();
    let runtime = serde_json::to_value(service.get_runtime_config().await.unwrap()).unwrap();
    database.drop().await;

    for entry in config["entries"].as_array().unwrap() {
        assert!(entry["category"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(
            entry["description_ko"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
    }
    assert!(!config.to_string().contains("catalog-test-secret"));
    assert!(!runtime.to_string().contains("catalog-test-secret"));
    assert_eq!(runtime["current"]["rateLimitWarningPct"], 77);
    assert_eq!(runtime["defaults"]["rateLimitWarningPct"], 80);
    assert!(runtime["current"].get("legacyKey").is_none());
    assert!(!runtime.to_string().contains("hidden-runtime-marker"));
    assert_eq!(
        runtime["current"]["rateLimitDangerPct"],
        runtime["defaults"]["rateLimitDangerPct"]
    );
    assert_eq!(runtime["explicit_keys"], json!(["rateLimitWarningPct"]));
    let metadata = runtime["key_metadata"].as_object().unwrap();
    let defaults = runtime["defaults"].as_object().unwrap();
    assert_eq!(metadata.len(), defaults.len());
    assert!(defaults.keys().all(|key| metadata.contains_key(key)));
    assert!(
        metadata
            .values()
            .all(|item| item["label_ko"].as_str().is_some_and(|s| !s.is_empty()))
    );
}
