use std::collections::HashSet;

use serde_json::{Map, Value, json};

use crate::config::RuntimeSettingsConfig;

use super::{RUNTIME_CONFIG_EXPLICIT_KEYS_META, explicit_runtime_config_keys};

pub(super) struct RuntimeKey {
    pub(super) key: &'static str,
    pub(super) label_ko: &'static str,
    accepts: fn(&Value) -> bool,
    pub(super) default: fn() -> Value,
    pub(super) yaml: fn(&RuntimeSettingsConfig) -> Option<Value>,
}

pub(super) const RUNTIME_KEYS: &[RuntimeKey] = &[
    RuntimeKey {
        key: "rateLimitWarningPct",
        label_ko: "사용량 주의 표시 (%)",
        accepts: Value::is_u64,
        default: || json!(80),
        yaml: |runtime| runtime.rate_limit_warning_pct.map(Value::from),
    },
    RuntimeKey {
        key: "rateLimitDangerPct",
        label_ko: "사용량 위험 표시 (%)",
        accepts: Value::is_u64,
        default: || json!(95),
        yaml: |runtime| runtime.rate_limit_danger_pct.map(Value::from),
    },
    RuntimeKey {
        key: "rateLimitStaleSec",
        label_ko: "사용량 정보 유효 시간 (초)",
        accepts: |value| value.is_u64() && value.is_i64(),
        default: || json!(600),
        yaml: |runtime| runtime.rate_limit_stale_sec.map(Value::from),
    },
    RuntimeKey {
        key: "dispatchRateLimitGateEnabled",
        label_ko: "사용량이 많으면 자동 진행 멈추기",
        accepts: Value::is_boolean,
        default: || json!(true),
        yaml: |runtime| runtime.dispatch_rate_limit_gate_enabled.map(Value::from),
    },
    RuntimeKey {
        key: "dispatchRateLimitGateDangerPct",
        label_ko: "자동 진행을 멈출 사용량 (%)",
        accepts: Value::is_u64,
        default: || json!(100),
        yaml: |runtime| runtime.dispatch_rate_limit_gate_danger_pct.map(Value::from),
    },
];

pub(super) fn runtime_config_keys() -> impl Iterator<Item = &'static str> {
    RUNTIME_KEYS.iter().map(|item| item.key)
}

pub(super) fn accepts_runtime_value(key: &str, value: &Value) -> bool {
    RUNTIME_KEYS
        .iter()
        .any(|item| key == item.key && (item.accepts)(value))
}

pub(super) fn validate_runtime_values(
    values: &Map<String, Value>,
    patch: bool,
) -> Result<(), &'static str> {
    let valid = values.iter().all(|(key, value)| {
        if !patch && key == RUNTIME_CONFIG_EXPLICIT_KEYS_META {
            value.as_array().is_some_and(|keys| {
                keys.iter()
                    .all(|v| v.as_str().is_some_and(is_runtime_config_key))
            })
        } else {
            accepts_runtime_value(key, value)
                || (patch && value.is_null() && is_runtime_config_key(key))
        }
    });
    valid
        .then_some(())
        .ok_or("unsupported runtime configuration key or value type")
}

pub fn is_runtime_config_key(key: &str) -> bool {
    runtime_config_keys().any(|known| known == key)
}

/// Normalize a PUT while keeping explicit-override authority server-owned.
/// Supplied metadata is exact (including empty); metadata-less updates retain omitted
/// explicit overrides while promoting known submitted keys to explicit overrides.
pub(super) fn with_explicit_runtime_config_keys(
    mut values: Map<String, Value>,
    saved_values: Option<&Map<String, Value>>,
) -> Map<String, Value> {
    let explicit_keys = match values.get(RUNTIME_CONFIG_EXPLICIT_KEYS_META) {
        Some(_) => explicit_runtime_config_keys(&values),
        None => {
            let mut explicit_keys = saved_values
                .map(explicit_runtime_config_keys)
                .unwrap_or_default();
            for key in explicit_keys.iter() {
                if values.contains_key(key) {
                    continue;
                }
                if let Some(value) = saved_values.and_then(|saved| saved.get(key)) {
                    values.insert(key.clone(), value.clone());
                }
            }
            explicit_keys.extend(
                values
                    .keys()
                    .filter(|key| is_runtime_config_key(key))
                    .cloned(),
            );
            explicit_keys
        }
    };
    mark_runtime_keys(values, explicit_keys)
}

pub(super) fn mark_runtime_keys(
    mut values: Map<String, Value>,
    explicit_keys: HashSet<String>,
) -> Map<String, Value> {
    let mut keys = explicit_keys.into_iter().collect::<Vec<_>>();
    keys.sort();
    values.insert(
        RUNTIME_CONFIG_EXPLICIT_KEYS_META.to_string(),
        Value::Array(keys.into_iter().map(Value::String).collect()),
    );
    values
}
