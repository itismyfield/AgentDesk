use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use axum::http::StatusCode;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::error::{AppError as ServiceError, AppResult as ServiceResult, ErrorCode};

mod catalog;
use catalog::CONFIG_KEYS;
pub use catalog::{RuntimeConfigResponse, SettingsConfigEntriesResponse, SettingsConfigEntry};
mod resolve;
mod runtime_config_put;
pub mod startup;
pub use resolve::{
    CONTEXT_COMPACT_LOWER_BOUND_TOKENS, CONTEXT_COMPACT_PERCENT, CONTEXT_COMPACT_PERCENT_CLAUDE,
    CONTEXT_COMPACT_PERCENT_CODEX, DISPATCH_GATE_DANGER_PCT, DISPATCH_GATE_ENABLED,
    RATE_LIMIT_STALE_SEC, Resolved, RowSetting, RuntimeSetting, SettingSource, resolve_row,
    resolve_with_kv,
};
pub use runtime_config_put::is_runtime_config_key;
use runtime_config_put::{
    RUNTIME_KEYS, accepts_runtime_value, mark_runtime_keys, runtime_config_keys,
    validate_runtime_values, with_explicit_runtime_config_keys,
};

const RETIRED_SETTINGS_JSON_KEYS: &[&str] = &[
    "autoUpdateEnabled",
    "autoUpdateNoticePending",
    "oauthAutoSwap",
    "officeWorkflowPack",
    "providerModelConfig",
    "messengerChannels",
    "officePackProfiles",
    "officePackHydratedPacks",
];

const RETIRED_CONFIG_KEYS: &[&str] = &[
    "max_chain_depth",
    "context_clear_percent",
    "context_clear_idle_minutes",
    "counter_model_review_enabled",
    "narrate_progress",
    "kanban_human_alert_channel_id",
    "pm_decision_gate_enabled",
    "escalation-settings-override",
    "merge_automation_enabled",
    "merge_strategy",
    "merge_strategy_mode",
    "merge_allowed_authors",
    "maxReviewRounds",
    "maxChainDepth",
    "inProgressStaleMin",
    "requestedAckTimeoutMin",
    "long_turn_alert_interval_min",
    "health_port",
    "test_tier_write",
    "kanban_manager_channel_id",
];

pub(crate) const RETIRED_CONFIG_KEY_PREFIXES: &[&str] =
    &["merge_strategy_mode:card:", "escalation_thread:"];

pub const RUNTIME_CONFIG_EXPLICIT_KEYS_META: &str = "__runtimeConfigExplicitKeys";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KvSeedAction {
    Put { key: String, value: String },
    PutIfAbsent { key: String, value: String },
    Delete { key: String },
}

#[derive(Clone)]
pub struct SettingsService {
    pg_pool: Option<sqlx::PgPool>,
    config: Arc<crate::config::Config>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
#[serde(transparent)]
pub struct SettingsDocument(pub Value);

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct SettingsOkResponse {
    pub ok: bool,
}

impl SettingsOkResponse {
    pub fn ok() -> Self {
        Self { ok: true }
    }
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct SettingsConfigPatchResponse {
    pub ok: bool,
    pub updated: usize,
    pub rejected: Vec<String>,
}

impl SettingsConfigPatchResponse {
    pub fn new(updated: usize, rejected: Vec<String>) -> Self {
        Self {
            ok: true,
            updated,
            rejected,
        }
    }
}

impl SettingsService {
    pub fn new(pg_pool: Option<sqlx::PgPool>, config: Arc<crate::config::Config>) -> Self {
        Self { pg_pool, config }
    }

    fn pg_pool(&self, operation: &'static str) -> ServiceResult<&sqlx::PgPool> {
        self.pg_pool
            .as_ref()
            .ok_or_else(|| pg_unavailable_error(operation))
    }

    pub async fn get_settings(&self) -> ServiceResult<SettingsDocument> {
        let pool = self.pg_pool("get_settings.pg_pool")?;
        let value = sqlx::query_scalar::<_, String>("SELECT value FROM kv_meta WHERE key = $1")
            .bind("settings")
            .fetch_optional(pool)
            .await
            .map_err(|error| {
                ServiceError::database(error.to_string()).with_operation("get_settings.load_pg")
            })?
            .unwrap_or_else(|| "{}".to_string());

        Ok(SettingsDocument(
            serde_json::from_str(&value).unwrap_or_else(|_| json!({})),
        ))
    }

    pub async fn put_settings(&self, body: Value) -> ServiceResult<SettingsOkResponse> {
        let pool = self.pg_pool("put_settings.pg_pool")?;
        let normalized = prune_retired_settings_keys(body);
        let value_str = serde_json::to_string(&normalized).unwrap_or_else(|_| "{}".to_string());

        upsert_kv(pool, "settings", &value_str)
            .await
            .map_err(|error| {
                ServiceError::database(error.to_string()).with_operation("put_settings.upsert_pg")
            })?;

        Ok(SettingsOkResponse::ok())
    }

    pub async fn get_config_entries(&self) -> ServiceResult<SettingsConfigEntriesResponse> {
        let pool = self.pg_pool("get_config_entries.pg_pool")?;
        let pg_values = load_pg_kv_values(pool).await?;
        Ok(catalog::config_entries(self.config.as_ref(), &pg_values))
    }

    pub async fn patch_config_entries(
        &self,
        body: Value,
    ) -> ServiceResult<SettingsConfigPatchResponse> {
        let entries = body.as_object().ok_or_else(|| {
            ServiceError::bad_request("expected JSON object")
                .with_code(ErrorCode::Settings)
                .with_operation("patch_config_entries.validate_body")
        })?;
        let pool = self.pg_pool("patch_config_entries.pg_pool")?;
        let mut updated = 0;
        let mut rejected = Vec::new();

        for (key, value) in entries {
            if !CONFIG_KEYS
                .iter()
                .any(|item| item.key == key && item.editable())
            {
                rejected.push(key.clone());
                continue;
            }
            let v = match value {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            upsert_kv(pool, key, &v).await.map_err(|error| {
                ServiceError::database(error.to_string())
                    .with_operation("patch_config_entries.upsert_pg")
                    .with_context("key", key)
            })?;
            updated += 1;
        }

        if !rejected.is_empty() {
            tracing::warn!(
                "patch_config_entries: rejected unknown keys: {:?}",
                rejected
            );
        }

        Ok(SettingsConfigPatchResponse::new(updated, rejected))
    }

    pub async fn get_runtime_config(&self) -> ServiceResult<RuntimeConfigResponse> {
        let pool = self.pg_pool("get_runtime_config.pg_pool")?;
        let saved_raw =
            sqlx::query_scalar::<_, String>("SELECT value FROM kv_meta WHERE key = $1 LIMIT 1")
                .bind("runtime-config")
                .fetch_optional(pool)
                .await
                .map_err(|_| runtime_db_error("get_runtime_config.load_pg"))?;
        Ok(catalog::runtime_config(
            self.config.as_ref(),
            saved_raw.as_deref(),
        ))
    }

    pub async fn put_runtime_config(&self, body: Value) -> ServiceResult<SettingsOkResponse> {
        if let Value::Object(values) = &body {
            validate_runtime_values(values, false).map_err(ServiceError::bad_request)?;
        }
        let mut tx =
            begin_runtime_config_write(self.pg_pool("put_runtime_config.pg_pool")?).await?;
        let body = match body {
            Value::Object(values) => {
                let saved = if values.contains_key(RUNTIME_CONFIG_EXPLICIT_KEYS_META) {
                    None
                } else {
                    saved_runtime_object(&mut tx).await?
                };
                Value::Object(with_explicit_runtime_config_keys(values, saved.as_ref()))
            }
            other => other,
        };
        commit_runtime_config(tx, &body.to_string()).await?;
        Ok(SettingsOkResponse::ok())
    }

    pub async fn patch_runtime_config(
        &self,
        mut updates: Map<String, Value>,
    ) -> ServiceResult<RuntimeConfigResponse> {
        validate_runtime_values(&updates, true).map_err(ServiceError::bad_request)?;
        if updates.is_empty() {
            return self.get_runtime_config().await;
        }
        let cleared: Vec<_> = updates
            .iter()
            .filter(|(_, value)| value.is_null())
            .map(|(key, _)| key.clone())
            .collect();
        updates.retain(|_, value| !value.is_null());
        let mut explicit: HashSet<_> = updates.keys().cloned().collect();
        let mut tx =
            begin_runtime_config_write(self.pg_pool("patch_runtime_config.pg_pool")?).await?;
        let merged = sqlx::query_scalar::<_, sqlx::types::Json<Map<String, Value>>>(
            "SELECT ((CASE WHEN jsonb_typeof(value::jsonb) = 'object' THEN value::jsonb ELSE '{}'::jsonb END)
                    - $1::text[]) || $2::jsonb FROM kv_meta WHERE key = 'runtime-config' FOR UPDATE"
        )
        .bind(&cleared)
        .bind(sqlx::types::Json(&updates))
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| runtime_db_error("patch_runtime_config.merge_pg"))?
        .map(|merged| merged.0)
        .unwrap_or(updates);
        explicit.extend(explicit_runtime_config_keys(&merged));
        let raw = Value::Object(mark_runtime_keys(merged, explicit)).to_string();
        commit_runtime_config(tx, &raw).await?;
        Ok(catalog::runtime_config(self.config.as_ref(), Some(&raw)))
    }
}

async fn upsert_kv(pool: &sqlx::PgPool, key: &str, value: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO kv_meta (key, value)
         VALUES ($1, $2)
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(key)
    .bind(value)
    .execute(pool)
    .await
    .map(|_| ())
}

fn pg_unavailable_error(operation: &'static str) -> ServiceError {
    ServiceError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        ErrorCode::Database,
        "postgres pool not configured",
    )
    .with_operation(operation)
}

fn prune_retired_settings_keys(mut body: Value) -> Value {
    if let Some(obj) = body.as_object_mut() {
        for key in RETIRED_SETTINGS_JSON_KEYS {
            obj.remove(*key);
        }
    }
    body
}

pub(crate) fn config_default_seed_actions(config: &crate::config::Config) -> Vec<KvSeedAction> {
    let reset = config.runtime.reset_overrides_on_restart;
    let mut actions = Vec::new();
    for item in CONFIG_KEYS.iter().filter(|item| item.editable()) {
        let key = item.key.to_string();
        match item.baseline(config) {
            Some((value, source)) if reset || source == "yaml" => {
                actions.push(KvSeedAction::Put { key, value })
            }
            Some((value, _)) => actions.push(KvSeedAction::PutIfAbsent { key, value }),
            None if reset => actions.push(KvSeedAction::Delete { key }),
            None => {}
        }
    }

    actions.push(KvSeedAction::PutIfAbsent {
        key: "workspace_root".to_string(),
        value: crate::runtime_layout::REPO_ROOT.to_string(),
    });
    actions
}

async fn load_pg_kv_values(pool: &sqlx::PgPool) -> ServiceResult<HashMap<String, String>> {
    let rows: Vec<(String, Option<String>)> = sqlx::query_as("SELECT key, value FROM kv_meta")
        .fetch_all(pool)
        .await
        .map_err(|error| {
            ServiceError::database(format!("load postgres kv_meta: {error}"))
                .with_operation("settings.load_pg_kv_values")
        })?;
    Ok(rows
        .into_iter()
        .map(|(key, value)| (key, value.unwrap_or_default()))
        .collect())
}

fn runtime_db_error(operation: &'static str) -> ServiceError {
    ServiceError::internal("runtime configuration storage operation failed")
        .with_code(ErrorCode::Database)
        .with_operation(operation)
}

async fn begin_runtime_config_write(
    pool: &sqlx::PgPool,
) -> ServiceResult<sqlx::Transaction<'static, sqlx::Postgres>> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|_| runtime_db_error("runtime_config.begin_pg"))?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind("runtime-config")
        .execute(&mut *tx)
        .await
        .map_err(|_| runtime_db_error("runtime_config.lock_pg"))?;
    Ok(tx)
}

async fn saved_runtime_object(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> ServiceResult<Option<Map<String, Value>>> {
    let raw = sqlx::query_scalar::<_, String>(
        "SELECT value FROM kv_meta WHERE key = 'runtime-config' FOR UPDATE",
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(|_| runtime_db_error("runtime_config.load_pg"))?;
    Ok(raw.and_then(|raw| serde_json::from_str(&raw).ok()))
}

async fn commit_runtime_config(
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    value_str: &str,
) -> ServiceResult<()> {
    sqlx::query(
        "INSERT INTO kv_meta (key, value, expires_at)
         VALUES ('runtime-config', $1, NULL)
         ON CONFLICT (key) DO UPDATE
             SET value = EXCLUDED.value,
                 expires_at = EXCLUDED.expires_at",
    )
    .bind(value_str)
    .execute(&mut *tx)
    .await
    .map_err(|_| runtime_db_error("put_runtime_config.upsert_runtime_config_pg"))?;
    sqlx::query("DELETE FROM kv_meta WHERE key = ANY($1)")
        .bind(runtime_config_keys().collect::<Vec<_>>())
        .execute(&mut *tx)
        .await
        .map_err(|_| runtime_db_error("put_runtime_config.delete_scalar_pg"))?;
    tx.commit()
        .await
        .map_err(|_| runtime_db_error("runtime_config.commit_pg"))
}

fn runtime_config_yaml_overrides(config: &crate::config::Config) -> Map<String, Value> {
    RUNTIME_KEYS
        .iter()
        .filter_map(|item| Some((item.key.to_string(), (item.yaml)(&config.runtime)?)))
        .collect()
}

fn runtime_config_defaults_map(config: &crate::config::Config) -> Map<String, Value> {
    let mut defaults: Map<_, _> = RUNTIME_KEYS
        .iter()
        .map(|item| (item.key.to_string(), (item.default)()))
        .collect();
    defaults.extend(runtime_config_yaml_overrides(config));
    defaults
}

pub(crate) fn explicit_runtime_config_keys(values: &Map<String, Value>) -> HashSet<String> {
    values
        .get(RUNTIME_CONFIG_EXPLICIT_KEYS_META)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|key| {
            values
                .get(*key)
                .is_some_and(|value| accepts_runtime_value(key, value))
        })
        .map(ToOwned::to_owned)
        .collect()
}

pub async fn seed_runtime_config_defaults_pg(
    pool: &sqlx::PgPool,
    config: &crate::config::Config,
) -> Result<(), String> {
    let mut tx = begin_runtime_config_write(pool)
        .await
        .map_err(|error| error.to_string())?;
    let saved_obj = saved_runtime_object(&mut tx)
        .await
        .map_err(|error| error.to_string())?;
    let target = seeded_runtime_config_map(saved_obj, config);
    commit_runtime_config(tx, &Value::Object(target).to_string())
        .await
        .map_err(|error| error.to_string())
}

fn seeded_runtime_config_map(
    saved: Option<Map<String, Value>>,
    config: &crate::config::Config,
) -> Map<String, Value> {
    let defaults = runtime_config_defaults_map(config);
    let Some(saved) = saved.filter(|_| !config.runtime.reset_overrides_on_restart) else {
        return defaults;
    };
    let explicit_keys = explicit_runtime_config_keys(&saved);
    if !saved.contains_key(RUNTIME_CONFIG_EXPLICIT_KEYS_META) {
        let mut current = saved;
        current.extend(runtime_config_yaml_overrides(config));
        return current;
    }
    let mut current = defaults;
    for key in &explicit_keys {
        if let Some(value) = saved.get(key) {
            current.insert(key.clone(), value.clone());
        }
    }
    mark_runtime_keys(current, explicit_keys)
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    #[cfg(test)]
    use super::*;
    #[cfg(test)]
    use serde_json::json;

    pub struct TestDatabase {
        _lifecycle: crate::db::postgres::PostgresTestLifecycleGuard,
        admin_url: String,
        database_name: String,
        database_url: String,
    }

    impl TestDatabase {
        pub async fn create() -> Self {
            crate::db::postgres::postgres_test_database_url_base().expect(
                "POSTGRES_TEST_DATABASE_URL_BASE required for settings runtime-config PG tests",
            ); // agentdesk-audit: allow-unwrap — test-only fixture: a missing or unreachable PostgreSQL fails the test instead of passing silently
            let lifecycle = crate::db::postgres::lock_test_lifecycle();
            Self::create_with_lifecycle(lifecycle).await
        }

        async fn create_with_lifecycle(
            lifecycle: crate::db::postgres::PostgresTestLifecycleGuard,
        ) -> Self {
            let admin_url = crate::db::dispatch_test_db::postgres_admin_database_url();
            let database_name = format!("agentdesk_settings_{}", uuid::Uuid::new_v4().simple());
            let database_url = format!(
                "{}/{}",
                crate::db::dispatch_test_db::postgres_base_database_url(),
                database_name
            );
            crate::db::postgres::create_test_database(
                &admin_url,
                &database_name,
                "settings runtime-config pg tests",
            )
            .await
            .expect("create settings postgres test db");
            Self {
                _lifecycle: lifecycle,
                admin_url,
                database_name,
                database_url,
            }
        }

        pub async fn connect(&self) -> sqlx::PgPool {
            let pool = crate::db::postgres::connect_test_pool(
                &self.database_url,
                "settings runtime-config pg tests",
            )
            .await
            .expect("connect settings postgres test db");
            sqlx::query(
                "CREATE TABLE kv_meta (
                    key TEXT PRIMARY KEY,
                    value TEXT,
                    expires_at TIMESTAMPTZ
                )",
            )
            .execute(&pool)
            .await
            .expect("create settings kv_meta table");
            pool
        }

        pub async fn drop(self) {
            crate::db::postgres::drop_test_database(
                &self.admin_url,
                &self.database_name,
                "settings runtime-config pg tests",
            )
            .await
            .expect("drop settings postgres test db");
        }
    }

    #[cfg(test)]
    pub(super) async fn upsert_test_kv(pool: &sqlx::PgPool, key: &str, value: &str) {
        sqlx::query(
            "INSERT INTO kv_meta (key, value, expires_at)
             VALUES ($1, $2, NULL)
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
        )
        .bind(key)
        .bind(value)
        .execute(pool)
        .await
        .unwrap_or_else(|error| panic!("upsert test kv_meta {key}: {error}"));
    }

    #[cfg(test)]
    async fn seed_runtime_scalar_mirrors(pool: &sqlx::PgPool) {
        for key in runtime_config_keys() {
            upsert_test_kv(pool, key, &format!("legacy-{key}")).await;
        }
    }

    #[cfg(test)]
    async fn assert_runtime_blob_and_no_mirrors(pool: &sqlx::PgPool, expected: &Value) {
        let blob = sqlx::query_scalar::<_, String>(
            "SELECT value FROM kv_meta WHERE key = 'runtime-config'",
        )
        .fetch_one(pool)
        .await
        .expect("load authoritative runtime-config blob");
        assert_eq!(
            serde_json::from_str::<Value>(&blob).expect("parse authoritative runtime-config blob"),
            *expected
        );

        for key in runtime_config_keys() {
            let scalar =
                sqlx::query_scalar::<_, String>("SELECT value FROM kv_meta WHERE key = $1")
                    .bind(key)
                    .fetch_optional(pool)
                    .await
                    .unwrap_or_else(|error| panic!("load runtime scalar {key}: {error}"));
            assert_eq!(
                scalar, None,
                "legacy runtime scalar {key} must stay deleted"
            );
        }
    }

    #[tokio::test]
    async fn retired_merge_config_keys_stay_unregistered_pg() {
        let database = TestDatabase::create().await;
        let pool = database.connect().await;
        let config = Arc::new(crate::config::Config::default());
        let service = SettingsService::new(Some(pool.clone()), config.clone());
        let mut keys = CONFIG_KEYS.iter().map(|item| item.key);
        assert!(!keys.any(|key| key.starts_with("merge_")));
        let actions = config_default_seed_actions(&config);
        let retired = [
            "merge_automation_enabled",
            "merge_strategy",
            "merge_strategy_mode",
            "merge_allowed_authors",
            "maxReviewRounds",
            "maxChainDepth",
            "inProgressStaleMin",
            "requestedAckTimeoutMin",
            "long_turn_alert_interval_min",
            "health_port",
            "test_tier_write",
            "kanban_manager_channel_id",
        ];
        for key in retired {
            upsert_test_kv(&pool, key, "legacy").await;
            assert!(!actions.iter().any(|action| matches!(action, KvSeedAction::Put { key: k, .. } | KvSeedAction::PutIfAbsent { key: k, .. } if k == key)));
            let response = service
                .patch_config_entries(json!({key: "revived"}))
                .await
                .unwrap();
            assert_eq!(response.updated, 0);
            assert_eq!(response.rejected, vec![key]);
        }
        let entries = service.get_config_entries().await.unwrap().entries;
        assert!(entries.iter().all(|entry| !entry.key.starts_with("merge_")));
        assert!(
            entries
                .iter()
                .all(|entry| !retired.contains(&entry.key.as_str()))
        );
        database.drop().await;
    }

    #[test]
    fn settings_response_dtos_serialize_existing_contract_fields() {
        let response = SettingsConfigEntriesResponse {
            entries: vec![SettingsConfigEntry {
                key: "context_compact_percent".to_string(),
                value: Some("70".to_string()),
                category: "context".to_string(),
                label_ko: "컨텍스트 compact 임계값 (%)".to_string(),
                label_en: "Context Compact Threshold (%)".to_string(),
                description_ko: "컨텍스트 압축을 시작하는 사용률입니다. 제공자별 값이 있으면 그 값이 우선합니다.",
                default_value: Some("60".to_string()),
                baseline: Some("60".to_string()),
                baseline_source: Some("hardcoded".to_string()),
                override_active: true,
                editable: true,
                restart_behavior: "persist-live-override".to_string(),
            }],
        };

        let value = serde_json::to_value(response).expect("serialize settings config response");
        assert_eq!(value["entries"][0]["key"], json!("context_compact_percent"));
        assert_eq!(value["entries"][0]["default"], json!("60"));
        assert_eq!(
            value["entries"][0]["restart_behavior"],
            json!("persist-live-override")
        );
    }

    #[test]
    fn settings_write_response_serializes_ok_contract() {
        let value =
            serde_json::to_value(SettingsOkResponse::ok()).expect("serialize settings ok response");
        assert_eq!(value, json!({"ok": true}));
    }

    #[test]
    fn seeded_runtime_config_applies_yaml_overrides_over_seeded_defaults() {
        let saved_obj = runtime_config_defaults_map(&crate::config::Config::default());
        let mut config = crate::config::Config::default();
        config.runtime.dispatch_rate_limit_gate_enabled = Some(false);
        config.runtime.dispatch_rate_limit_gate_danger_pct = Some(95);
        config.runtime.rate_limit_stale_sec = Some(900);

        let seeded = seeded_runtime_config_map(Some(saved_obj), &config);

        assert_eq!(
            seeded.get("dispatchRateLimitGateEnabled"),
            Some(&json!(false))
        );
        assert_eq!(
            seeded.get("dispatchRateLimitGateDangerPct"),
            Some(&json!(95))
        );
        assert_eq!(seeded.get("rateLimitStaleSec"), Some(&json!(900)));
    }

    #[test]
    fn seeded_runtime_config_preserves_explicit_api_overrides_over_yaml() {
        let mut saved_obj = runtime_config_defaults_map(&crate::config::Config::default());
        saved_obj.insert("dispatchRateLimitGateEnabled".to_string(), json!(true));
        saved_obj.insert("dispatchRateLimitGateDangerPct".to_string(), json!(100));
        saved_obj.insert("rateLimitStaleSec".to_string(), json!(600));
        saved_obj.insert(
            RUNTIME_CONFIG_EXPLICIT_KEYS_META.to_string(),
            json!([
                "dispatchRateLimitGateEnabled",
                "dispatchRateLimitGateDangerPct",
                "rateLimitStaleSec"
            ]),
        );
        let mut config = crate::config::Config::default();
        config.runtime.dispatch_rate_limit_gate_enabled = Some(false);
        config.runtime.dispatch_rate_limit_gate_danger_pct = Some(95);
        config.runtime.rate_limit_stale_sec = Some(900);

        let seeded = seeded_runtime_config_map(Some(saved_obj), &config);

        assert_eq!(
            seeded.get("dispatchRateLimitGateEnabled"),
            Some(&json!(true))
        );
        assert_eq!(
            seeded.get("dispatchRateLimitGateDangerPct"),
            Some(&json!(100))
        );
        assert_eq!(seeded.get("rateLimitStaleSec"), Some(&json!(600)));
        assert!(
            seeded
                .get(RUNTIME_CONFIG_EXPLICIT_KEYS_META)
                .and_then(Value::as_array)
                .is_some_and(|keys| keys.len() == 3)
        );
    }

    #[test]
    fn seeded_runtime_config_rebases_non_explicit_saved_values() {
        let mut saved_obj = runtime_config_defaults_map(&crate::config::Config::default());
        saved_obj.insert("dispatchRateLimitGateEnabled".to_string(), json!(true));
        saved_obj.insert("dispatchRateLimitGateDangerPct".to_string(), json!(100));
        saved_obj.insert("rateLimitStaleSec".to_string(), json!(600));
        saved_obj.insert(
            RUNTIME_CONFIG_EXPLICIT_KEYS_META.to_string(),
            json!(["rateLimitStaleSec"]),
        );
        let mut config = crate::config::Config::default();
        config.runtime.dispatch_rate_limit_gate_enabled = Some(false);
        config.runtime.dispatch_rate_limit_gate_danger_pct = Some(95);
        config.runtime.rate_limit_stale_sec = Some(900);

        let seeded = seeded_runtime_config_map(Some(saved_obj), &config);

        assert_eq!(
            seeded.get("dispatchRateLimitGateEnabled"),
            Some(&json!(false)),
            "non-explicit full-dashboard save values must not freeze YAML/default gate settings"
        );
        assert_eq!(
            seeded.get("dispatchRateLimitGateDangerPct"),
            Some(&json!(95)),
            "non-explicit gate threshold follows YAML/default baseline"
        );
        assert_eq!(
            seeded.get("rateLimitStaleSec"),
            Some(&json!(600)),
            "explicit API override still wins over YAML"
        );
    }

    #[test]
    fn seeded_runtime_config_preserves_intentional_empty_explicit_metadata() {
        let mut saved_obj = runtime_config_defaults_map(&crate::config::Config::default());
        saved_obj.insert("rateLimitDangerPct".to_string(), json!(8));
        saved_obj.insert(RUNTIME_CONFIG_EXPLICIT_KEYS_META.to_string(), json!([]));
        let mut config = crate::config::Config::default();
        config.runtime.rate_limit_danger_pct = Some(4);

        let seeded = seeded_runtime_config_map(Some(saved_obj), &config);

        assert_eq!(seeded.get("rateLimitDangerPct"), Some(&json!(4)));
        assert_eq!(
            seeded.get(RUNTIME_CONFIG_EXPLICIT_KEYS_META),
            Some(&json!([])),
            "an empty dashboard list must remain authoritative after startup"
        );
    }

    #[test]
    fn explicit_runtime_config_keys_respects_payload_metadata() {
        let mut values = runtime_config_defaults_map(&crate::config::Config::default());
        values.insert(
            RUNTIME_CONFIG_EXPLICIT_KEYS_META.to_string(),
            json!(["rateLimitStaleSec"]),
        );

        let keys = explicit_runtime_config_keys(&values);

        assert_eq!(keys.len(), 1);
        assert!(keys.contains("rateLimitStaleSec"));
        assert!(!keys.contains("dispatchRateLimitGateEnabled"));
    }

    #[test]
    fn metadata_less_runtime_config_preserves_omitted_explicit_override() {
        let saved = json!({
            "rateLimitDangerPct": 7,
            "rateLimitWarningPct": 5,
            "rateLimitStaleSec": 600,
            RUNTIME_CONFIG_EXPLICIT_KEYS_META: ["rateLimitDangerPct"]
        })
        .as_object()
        .cloned()
        .expect("saved runtime config object");
        let values = json!({"rateLimitWarningPct": 4, "privateBlobField": true})
            .as_object()
            .cloned()
            .expect("runtime config object");

        let marked = with_explicit_runtime_config_keys(values, Some(&saved));

        assert_eq!(marked.get("rateLimitDangerPct"), Some(&json!(7)));
        assert_eq!(marked.get("rateLimitWarningPct"), Some(&json!(4)));
        assert_eq!(marked.get("rateLimitStaleSec"), None);
        assert_eq!(
            marked.get(RUNTIME_CONFIG_EXPLICIT_KEYS_META),
            Some(&json!(["rateLimitDangerPct", "rateLimitWarningPct"]))
        );
    }

    #[test]
    fn metadata_less_empty_runtime_config_omits_saved_non_explicit_keys() {
        let saved = json!({
            "rateLimitDangerPct": 7,
            "rateLimitStaleSec": 600,
            RUNTIME_CONFIG_EXPLICIT_KEYS_META: ["rateLimitDangerPct"]
        })
        .as_object()
        .cloned()
        .expect("saved runtime config object");

        let marked = with_explicit_runtime_config_keys(Map::new(), Some(&saved));

        assert_eq!(marked.get("rateLimitDangerPct"), Some(&json!(7)));
        assert_eq!(marked.get("rateLimitStaleSec"), None);
        assert_eq!(
            marked.get(RUNTIME_CONFIG_EXPLICIT_KEYS_META),
            Some(&json!(["rateLimitDangerPct"]))
        );
    }

    #[test]
    fn explicit_metadata_still_allows_full_replacement() {
        let saved = json!({
            "rateLimitDangerPct": 7,
            RUNTIME_CONFIG_EXPLICIT_KEYS_META: ["rateLimitDangerPct"]
        })
        .as_object()
        .cloned()
        .expect("saved runtime config object");
        let values = json!({
            "rateLimitWarningPct": 4,
            RUNTIME_CONFIG_EXPLICIT_KEYS_META: ["rateLimitWarningPct"]
        })
        .as_object()
        .cloned()
        .expect("explicit full-replacement runtime config object");

        let marked = with_explicit_runtime_config_keys(values, Some(&saved));

        assert_eq!(marked.get("rateLimitDangerPct"), None);
        assert_eq!(marked.get("rateLimitWarningPct"), Some(&json!(4)));
        assert_eq!(
            marked.get(RUNTIME_CONFIG_EXPLICIT_KEYS_META),
            Some(&json!(["rateLimitWarningPct"]))
        );
    }

    #[test]
    fn runtime_config_key_lookup_exposes_only_known_value_keys() {
        assert!(is_runtime_config_key("rateLimitDangerPct"));
        assert!(is_runtime_config_key("dispatchRateLimitGateEnabled"));
        assert!(!is_runtime_config_key("runtime-config"));
        assert!(!is_runtime_config_key(RUNTIME_CONFIG_EXPLICIT_KEYS_META));
        assert!(!is_runtime_config_key("privateBlobField"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn put_pg_runtime_config_object_and_non_object_keep_only_blob_authority() {
        let database = TestDatabase::create().await;
        let pool = database.connect().await;
        upsert_test_kv(&pool, "runtime-config", r#"{"old":true}"#).await;
        seed_runtime_scalar_mirrors(&pool).await;
        let service = SettingsService::new(
            Some(pool.clone()),
            Arc::new(crate::config::Config::default()),
        );

        service
            .put_runtime_config(json!({
                "rateLimitDangerPct": 7,
                "dispatchRateLimitGateEnabled": false,
                "rateLimitStaleSec": 900
            }))
            .await
            .expect("write object runtime-config through SettingsService");
        assert_runtime_blob_and_no_mirrors(
            &pool,
            &json!({
                "rateLimitDangerPct": 7,
                "dispatchRateLimitGateEnabled": false,
                "rateLimitStaleSec": 900,
                "__runtimeConfigExplicitKeys": [
                    "dispatchRateLimitGateEnabled",
                    "rateLimitDangerPct",
                    "rateLimitStaleSec"
                ]
            }),
        )
        .await;

        service
            .put_runtime_config(json!({
                "rateLimitDangerPct": 8,
                "__runtimeConfigExplicitKeys": []
            }))
            .await
            .expect("clear dashboard runtime override through SettingsService");
        assert_runtime_blob_and_no_mirrors(
            &pool,
            &json!({"rateLimitDangerPct": 8, "__runtimeConfigExplicitKeys": []}),
        )
        .await;

        seed_runtime_scalar_mirrors(&pool).await;
        service
            .put_runtime_config(json!(["non-object", 7, false]))
            .await
            .expect("write non-object runtime-config through SettingsService");
        assert_runtime_blob_and_no_mirrors(&pool, &json!(["non-object", 7, false])).await;

        drop(service);
        pool.close().await;
        database.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn metadata_less_put_pg_runtime_config_preserves_explicit_overrides_and_metadata_replaces_them()
     {
        let database = TestDatabase::create().await;
        let pool = database.connect().await;
        let service = SettingsService::new(
            Some(pool.clone()),
            Arc::new(crate::config::Config::default()),
        );

        service
            .put_runtime_config(json!({
                "rateLimitDangerPct": 7,
                "rateLimitWarningPct": 5,
                "rateLimitStaleSec": 600,
                RUNTIME_CONFIG_EXPLICIT_KEYS_META: ["rateLimitDangerPct"]
            }))
            .await
            .expect("write initial explicit runtime override");
        service
            .put_runtime_config(json!({"rateLimitWarningPct": 4}))
            .await
            .expect("metadata-less update preserves existing explicit override");
        assert_runtime_blob_and_no_mirrors(
            &pool,
            &json!({
                "rateLimitDangerPct": 7,
                "rateLimitWarningPct": 4,
                RUNTIME_CONFIG_EXPLICIT_KEYS_META: ["rateLimitDangerPct", "rateLimitWarningPct"]
            }),
        )
        .await;

        service
            .put_runtime_config(json!({
                "rateLimitWarningPct": 2,
                RUNTIME_CONFIG_EXPLICIT_KEYS_META: ["rateLimitWarningPct"]
            }))
            .await
            .expect("explicit metadata requests a full replacement");
        assert_runtime_blob_and_no_mirrors(
            &pool,
            &json!({
                "rateLimitWarningPct": 2,
                RUNTIME_CONFIG_EXPLICIT_KEYS_META: ["rateLimitWarningPct"]
            }),
        )
        .await;

        drop(service);
        pool.close().await;
        database.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn startup_pg_runtime_config_writer_keeps_blob_authority_without_mirror_reinsertion() {
        let database = TestDatabase::create().await;
        let pool = database.connect().await;
        upsert_test_kv(&pool, "runtime-config", r#"{"rateLimitDangerPct":99}"#).await;
        seed_runtime_scalar_mirrors(&pool).await;

        seed_runtime_config_defaults_pg(&pool, &crate::config::Config::default())
            .await
            .expect("seed runtime-config through the startup pool");

        assert_runtime_blob_and_no_mirrors(&pool, &json!({"rateLimitDangerPct": 99})).await;

        pool.close().await;
        database.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn runtime_config_pg_delete_failure_rolls_back_blob_and_every_mirror() {
        let database = TestDatabase::create().await;
        let pool = database.connect().await;
        let old_blob = r#"{"rateLimitDangerPct":4,"marker":"old"}"#;
        upsert_test_kv(&pool, "runtime-config", old_blob).await;
        seed_runtime_scalar_mirrors(&pool).await;
        sqlx::query(
            r#"
            CREATE FUNCTION reject_runtime_scalar_delete() RETURNS trigger AS $$
            BEGIN
                IF OLD.key = 'rateLimitDangerPct' THEN
                    RAISE EXCEPTION 'injected runtime scalar delete failure';
                END IF;
                RETURN OLD;
            END;
            $$ LANGUAGE plpgsql;
            "#,
        )
        .execute(&pool)
        .await
        .expect("install runtime scalar delete fault function");
        sqlx::query(
            "CREATE TRIGGER reject_runtime_scalar_delete_trigger
             BEFORE DELETE ON kv_meta
             FOR EACH ROW EXECUTE FUNCTION reject_runtime_scalar_delete()",
        )
        .execute(&pool)
        .await
        .expect("install runtime scalar delete fault trigger");
        let service = SettingsService::new(
            Some(pool.clone()),
            Arc::new(crate::config::Config::default()),
        );

        service
            .put_runtime_config(json!({"rateLimitDangerPct": 12}))
            .await
            .expect_err("injected delete failure must abort runtime-config write");

        let blob = sqlx::query_scalar::<_, String>(
            "SELECT value FROM kv_meta WHERE key = 'runtime-config'",
        )
        .fetch_one(&pool)
        .await
        .expect("load blob after rollback");
        assert_eq!(
            blob, old_blob,
            "blob upsert must roll back with mirror deletes"
        );
        for key in runtime_config_keys() {
            let scalar =
                sqlx::query_scalar::<_, String>("SELECT value FROM kv_meta WHERE key = $1")
                    .bind(key)
                    .fetch_one(&pool)
                    .await
                    .unwrap_or_else(|load_error| {
                        panic!("load runtime scalar {key} after rollback: {load_error}")
                    });
            assert_eq!(
                scalar,
                format!("legacy-{key}"),
                "runtime scalar {key} must survive transaction rollback"
            );
        }

        drop(service);
        pool.close().await;
        database.drop().await;
    }
}

/// Kept outside the PostgreSQL-backed `tests` module so the non-PG lanes run it.
#[cfg(test)]
mod retired_key_tests {
    use super::*;

    /// The retired human-alert key is deleted at boot and never seeded or
    /// listed as a config entry, so a leftover reader only ever sees no value.
    #[test]
    fn retired_human_alert_channel_key_is_deleted_and_unread() {
        let key = "kanban_human_alert_channel_id";
        let actions = config_default_seed_actions(&crate::config::Config::default());
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, KvSeedAction::Delete { key: k } if k == key))
        );
        assert!(!actions.iter().any(|action| matches!(action, KvSeedAction::Put { key: k, .. } | KvSeedAction::PutIfAbsent { key: k, .. } if k == key)));
        assert!(CONFIG_KEYS.iter().all(|item| item.key != key));
    }

    /// A YAML that still carries the retired human-alert channel field parses to
    /// the same config as one without it, and the field does not survive a round-trip.
    #[test]
    fn retired_human_alert_channel_config_field_is_gone() {
        let field = "human_alert_channel_id";
        let legacy_yaml = format!("relay_alert_threshold: 1\n{field}: \"2\"\n");
        let kanban: crate::config::KanbanConfig =
            serde_yaml::from_str(&legacy_yaml).expect("legacy YAML still parses");
        let without: crate::config::KanbanConfig =
            serde_yaml::from_str("relay_alert_threshold: 1\n").unwrap();
        assert_eq!(kanban, without, "retired field changed the parsed config");
        let round_trip = serde_yaml::to_string(&kanban).unwrap();
        assert!(!round_trip.contains(field), "retired field re-serialized");
    }
}

#[cfg(test)]
mod catalog_tests;
