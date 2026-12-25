use std::collections::HashMap;

use serde::Serialize;
use serde_json::Value;

use crate::config::{Config, RuntimeSettingsConfig};
use crate::services::provider_usage::policy::{DEFAULT_DANGER_PCT, DEFAULT_STALE_SEC};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingSource {
    KvOverride,
    Yaml,
    Default,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resolved<T> {
    pub value: T,
    pub source: SettingSource,
}

impl<T> Resolved<T> {
    pub fn configured(self) -> Option<T> {
        (self.source != SettingSource::Default).then_some(self.value)
    }
}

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
    yaml: fn(&RuntimeSettingsConfig) -> Option<u64>,
}

pub const CONTEXT_COMPACT_PERCENT_CODEX: RowSetting = RowSetting {
    kv_key: "context_compact_percent_codex",
    default: 100,
    yaml: |runtime| runtime.context_compact_percent_codex,
};

impl RowSetting {
    pub fn kv_key(&self) -> &'static str {
        self.kv_key
    }
}

impl<T: Copy + PartialEq> RuntimeSetting<T> {
    pub fn kv_override(&self, runtime_config: Option<&Value>) -> Option<T> {
        let object = runtime_config?.as_object()?;
        let value = object.get(self.kv_key).and_then(self.parse_kv)?;
        let authoritative = value != self.default
            || super::explicit_runtime_config_keys(object).contains(self.kv_key);
        authoritative.then_some(value)
    }
}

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

pub fn resolve_row(
    key: &RowSetting,
    rows: &HashMap<String, String>,
    yaml: Option<&Config>,
) -> Resolved<u64> {
    let kv = rows
        .get(key.kv_key)
        .and_then(|value| value.trim().parse::<u64>().ok());
    let yaml_value = yaml.and_then(|config| (key.yaml)(&config.runtime));
    layered(kv, yaml_value, key.default)
}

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
