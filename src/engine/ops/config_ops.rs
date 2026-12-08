use std::sync::Arc;

use futures::future::BoxFuture;
use rquickjs::{Ctx, Function, Object, Result as JsResult};
use sqlx::postgres::PgConnection;

use super::read_bridge::{ReadBridge, ReadCommand};

// ── Config ops ───────────────────────────────────────────────────

pub const RUNTIME_CONFIG_BLOB_KEY: &str = "runtime-config";

pub(super) fn register_config_ops<'js>(
    ctx: &Ctx<'js>,
    reads: Option<Arc<ReadBridge>>,
) -> JsResult<()> {
    let ad: Object<'js> = ctx.globals().get("agentdesk")?;
    let config_obj = Object::new(ctx.clone())?;
    let idle_workspace_minutes = crate::config::session_hosts::idle_cleanup_threshold().minutes();
    let idle_workspace_minutes =
        serde_json::Value::String(idle_workspace_minutes.to_string()).to_string();

    // __config_get_raw(key) → serialized JSON consumed by the JS wrapper below.
    config_obj.set(
        "__get_raw",
        Function::new(
            ctx.clone(),
            rquickjs::function::MutFn::from(move |key: String| -> String {
                if key == "idle_workspace_minutes" {
                    return idle_workspace_minutes.clone();
                }
                if let Some(reads) = reads.as_ref() {
                    return config_get_raw_pg(reads, &key);
                }
                config_get_without_kv(&key)
            }),
        )?,
    )?;

    ad.set("config", config_obj)?;

    // JS wrapper
    let _: rquickjs::Value = ctx.eval(
        r#"
        (function() {
            agentdesk.config.get = function(key) {
                return JSON.parse(agentdesk.config.__get_raw(key));
            };
        })();
        undefined;
    "#,
    )?;

    Ok(())
}

fn config_get_raw_pg(reads: &ReadBridge, key: &str) -> String {
    if key == RUNTIME_CONFIG_BLOB_KEY {
        return "null".to_string();
    }

    reads
        .read(ReadCommand::Config(ConfigRead {
            key: key.to_string(),
        }))
        .unwrap_or_else(|_error| config_get_without_kv(key))
}

/// A key-table key still resolves from YAML or its default when kv is unreadable.
fn config_get_without_kv(key: &str) -> String {
    resolved_config_value(key, &std::collections::HashMap::new())
        .unwrap_or_else(|| "null".to_string())
}

fn resolved_config_value(
    key: &str,
    rows: &std::collections::HashMap<String, String>,
) -> Option<String> {
    let live = crate::config_live_reload::current();
    crate::services::settings::policy_value(key, rows, live.as_deref())
        .map(|value| value.to_string())
}

/// The fixed `config.get` read run on the read bridge: a key-table key's rows, else the
/// scalar and then the allowlisted blob.
pub(super) struct ConfigRead {
    pub(super) key: String,
}

impl ConfigRead {
    pub(super) fn select<'c>(
        &'c self,
        connection: &'c mut PgConnection,
    ) -> BoxFuture<'c, Result<String, String>> {
        let key = self.key.as_str();
        Box::pin(async move {
            if let Some(row_keys) = crate::services::settings::policy_kv_rows(key) {
                let mut rows = std::collections::HashMap::new();
                for row_key in row_keys {
                    let value = sqlx::query_scalar::<_, Option<String>>(
                        "SELECT value FROM kv_meta WHERE key = $1",
                    )
                    .bind(row_key)
                    .fetch_optional(&mut *connection)
                    .await
                    .map_err(|error| {
                        format!("load postgres kv_meta {row_key} for {key}: {error}")
                    })?;
                    if let Some(value) = value.flatten() {
                        rows.insert(row_key.to_string(), value);
                    }
                }
                return Ok(resolved_config_value(key, &rows).unwrap_or_else(|| "null".into()));
            }
            let scalar =
                sqlx::query_scalar::<_, String>("SELECT value FROM kv_meta WHERE key = $1")
                    .bind(key)
                    .fetch_optional(&mut *connection)
                    .await
                    .map_err(|error| format!("load postgres kv_meta {key}: {error}"))?;

            let runtime_config = if should_load_runtime_config(key, scalar.as_deref()) {
                sqlx::query_scalar::<_, String>("SELECT value FROM kv_meta WHERE key = $1")
                    .bind(RUNTIME_CONFIG_BLOB_KEY)
                    .fetch_optional(&mut *connection)
                    .await
                    .map_err(|error| format!("load postgres runtime-config for {key}: {error}"))?
            } else {
                None
            };

            Ok(resolve_config_get_raw(
                key,
                scalar.as_deref(),
                runtime_config.as_deref(),
            ))
        })
    }
}

pub fn should_load_runtime_config(key: &str, scalar: Option<&str>) -> bool {
    key != RUNTIME_CONFIG_BLOB_KEY
        && scalar.is_none()
        && crate::services::settings::is_runtime_config_key(key)
}

pub fn resolve_config_get_raw(
    key: &str,
    scalar: Option<&str>,
    runtime_config: Option<&str>,
) -> String {
    if key == RUNTIME_CONFIG_BLOB_KEY {
        return "null".to_string();
    }
    if let Some(value) = scalar {
        return serde_json::to_string(value).unwrap_or_else(|_| "null".to_string());
    }
    if !crate::services::settings::is_runtime_config_key(key) {
        return "null".to_string();
    }

    // Keys outside the key table: the raw kv layer only, `null` when it has no value.
    runtime_config
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .and_then(|blob| {
            crate::services::settings::runtime_config_field(&blob, key)
                .and_then(|value| serde_json::to_string(value).ok())
        })
        .unwrap_or_else(|| "null".to_string())
}
