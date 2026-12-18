use std::collections::HashSet;

use serde_json::{Map, Value};

use super::{
    RUNTIME_CONFIG_EXPLICIT_KEYS_META, ServiceError, ServiceResult, explicit_runtime_config_keys,
};

type RuntimeKey = (&'static str, &'static str, fn(&Value) -> bool);

pub(super) const RUNTIME_KEYS: &[RuntimeKey] = &[
    ("rateLimitWarningPct", "사용량 주의 표시 (%)", Value::is_u64),
    ("rateLimitDangerPct", "사용량 위험 표시 (%)", Value::is_u64),
    (
        "rateLimitStaleSec",
        "사용량 정보 유효 시간 (초)",
        |v| v.is_u64() && v.is_i64(),
    ),
    (
        "dispatchRateLimitGateEnabled",
        "사용량이 많으면 자동 진행 멈추기",
        Value::is_boolean,
    ),
    (
        "dispatchRateLimitGateDangerPct",
        "자동 진행을 멈출 사용량 (%)",
        Value::is_u64,
    ),
];

pub(super) fn runtime_config_keys() -> impl Iterator<Item = &'static str> {
    RUNTIME_KEYS.iter().map(|&(key, _, _)| key)
}

pub(super) fn accepts_runtime_value(key: &str, value: &Value) -> bool {
    RUNTIME_KEYS
        .iter()
        .any(|&(known, _, accepts)| key == known && accepts(value))
}

pub(super) fn validate_runtime_values(
    values: &Map<String, Value>,
    patch: bool,
) -> ServiceResult<()> {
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
    if !valid {
        return Err(ServiceError::bad_request(
            "unsupported runtime configuration key or value type",
        ));
    }
    Ok(())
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
