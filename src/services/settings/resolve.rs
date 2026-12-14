use std::collections::HashMap;

use serde::Serialize;
use serde_json::Value;

use crate::config::{Config, RuntimeSettingsConfig};
use crate::services::provider_usage::policy::{DEFAULT_DANGER_PCT, DEFAULT_STALE_SEC};

/// The layer that supplied a resolved setting value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingSource {
    KvOverride,
    Yaml,
    Default,
}

/// A setting value and the layer it came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resolved<T> {
    pub value: T,
    pub source: SettingSource,
}

/// A runtime-config key: its field in the persisted blob, its YAML field and its default.
pub struct RuntimeSetting<T: 'static> {
    kv_key: &'static str,
    default: T,
    parse_kv: fn(&Value) -> Option<T>,
    yaml: fn(&RuntimeSettingsConfig) -> Option<T>,
}

pub const DISPATCH_GATE_ENABLED: RuntimeSetting<bool> = RuntimeSetting {
    kv_key: "dispatchRateLimitGateEnabled",
    default: true,
    parse_kv: Value::as_bool,
    yaml: |runtime| runtime.dispatch_rate_limit_gate_enabled,
};

pub const DISPATCH_GATE_DANGER_PCT: RuntimeSetting<u64> = RuntimeSetting {
    kv_key: "dispatchRateLimitGateDangerPct",
    default: DEFAULT_DANGER_PCT,
    parse_kv: Value::as_u64,
    yaml: |runtime| runtime.dispatch_rate_limit_gate_danger_pct.map(u64::from),
};

pub const RATE_LIMIT_STALE_SEC: RuntimeSetting<i64> = RuntimeSetting {
    kv_key: "rateLimitStaleSec",
    default: DEFAULT_STALE_SEC,
    parse_kv: Value::as_i64,
    yaml: |runtime| runtime.rate_limit_stale_sec.map(|value| value as i64),
};

pub struct RowSetting {
    kv_key: &'static str,
    default: u64,
    /// The key whose resolved value stands in when this key has no kv or YAML value.
    inherits: Option<&'static RowSetting>,
    yaml: fn(&RuntimeSettingsConfig) -> Option<u64>,
}

pub const CONTEXT_COMPACT_PERCENT: RowSetting = RowSetting {
    kv_key: "context_compact_percent",
    default: 60,
    inherits: None,
    yaml: |runtime| runtime.context_compact_percent,
};

pub const CONTEXT_COMPACT_PERCENT_CODEX: RowSetting = RowSetting {
    kv_key: "context_compact_percent_codex",
    default: 100,
    inherits: None,
    yaml: |runtime| runtime.context_compact_percent_codex,
};

pub const CONTEXT_COMPACT_PERCENT_CLAUDE: RowSetting = RowSetting {
    kv_key: "context_compact_percent_claude",
    default: 60,
    inherits: Some(&CONTEXT_COMPACT_PERCENT),
    yaml: |runtime| runtime.context_compact_percent_claude,
};

pub const CONTEXT_COMPACT_LOWER_BOUND_TOKENS: RowSetting = RowSetting {
    kv_key: "context_compact_lower_bound_tokens",
    default: crate::services::claude_compact_context::DEFAULT_CONTEXT_COMPACT_LOWER_BOUND_TOKENS,
    inherits: None,
    yaml: |runtime| runtime.context_compact_lower_bound_tokens,
};

impl RowSetting {
    pub fn kv_key(&self) -> &'static str {
        self.kv_key
    }

    /// The `kv_meta` rows [`resolve_row`] reads for this key.
    pub fn row_keys(&self) -> Vec<&'static str> {
        std::iter::successors(Some(self), |key| key.inherits)
            .map(|key| key.kv_key)
            .collect()
    }
}

impl<T: Copy + PartialEq> RuntimeSetting<T> {
    /// The persisted override in a parsed `runtime-config` blob; a wrongly typed value is no override.
    pub fn kv_override(&self, runtime_config: Option<&Value>) -> Option<T> {
        let object = runtime_config?.as_object()?;
        let value = object.get(self.kv_key).and_then(self.parse_kv)?;
        let authoritative = value != self.default
            || super::explicit_runtime_config_keys(object).contains(self.kv_key);
        authoritative.then_some(value)
    }
}

/// Resolve `key` when the kv layer was already read with [`RuntimeSetting::kv_override`].
pub fn resolve_with_kv<T: Copy>(
    key: &RuntimeSetting<T>,
    kv: Option<T>,
    yaml: Option<&Config>,
) -> Resolved<T> {
    layered(
        kv,
        yaml.and_then(|config| (key.yaml)(&config.runtime)),
        key.default,
    )
}

/// Resolve a row key from the `kv_meta` rows read for it; an unparsable row is no override.
pub fn resolve_row(
    key: &RowSetting,
    rows: &HashMap<String, String>,
    yaml: Option<&Config>,
) -> Resolved<u64> {
    let kv = rows
        .get(key.kv_key)
        .and_then(|value| value.trim().parse::<u64>().ok());
    let yaml_value = yaml.and_then(|config| (key.yaml)(&config.runtime));
    match key.inherits {
        Some(parent) if kv.is_none() && yaml_value.is_none() => resolve_row(parent, rows, yaml),
        _ => layered(kv, yaml_value, key.default),
    }
}

/// The one precedence every key-table key follows.
fn layered<T>(kv: Option<T>, yaml: Option<T>, default: T) -> Resolved<T> {
    if let Some(value) = kv {
        return Resolved {
            value,
            source: SettingSource::KvOverride,
        };
    }
    if let Some(value) = yaml {
        return Resolved {
            value,
            source: SettingSource::Yaml,
        };
    }
    Resolved {
        value: default,
        source: SettingSource::Default,
    }
}

#[cfg(test)]
mod tests;
