use std::collections::{BTreeMap, HashMap};

use serde::Serialize;
use serde_json::{Map, Value, json};

use super::{
    explicit_runtime_config_keys, runtime_config_defaults_map,
    runtime_config_put::{RUNTIME_KEYS, accepts_runtime_value},
};
use crate::config::Config;

pub(super) struct ConfigKey {
    pub key: &'static str,
    category: &'static str,
    label_ko: &'static str,
    label_en: &'static str,
    description_ko: &'static str,
    default_value: Option<&'static str>,
    yaml: fn(&Config) -> Option<u64>,
}

impl ConfigKey {
    /// The listening port is reported here but only `agentdesk.yaml` may change it.
    pub(super) fn editable(&self) -> bool {
        self.key != "server_port"
    }

    /// The value in force without a stored override, and the layer it comes from.
    pub(super) fn baseline(&self, config: &Config) -> Option<(String, &'static str)> {
        if let Some(value) = (self.yaml)(config) {
            let source = if self.editable() { "yaml" } else { "config" };
            return Some((value.to_string(), source));
        }
        self.default_value
            .map(|value| (value.to_string(), "hardcoded"))
    }
}

pub(super) const CONFIG_KEYS: &[ConfigKey] = &[
    ConfigKey {
        key: "kanban_relay_alert_threshold",
        category: "quality",
        label_ko: "릴레이 누락 신호 경보 임계",
        label_en: "Relay Signal Alert Threshold",
        description_ko: "시간당 릴레이 누락 경보를 보내는 기준 횟수입니다. 비어 있으면 신호별 기본값을 씁니다.",
        default_value: None,
        yaml: |config| config.kanban.relay_alert_threshold.map(Into::into),
    },
    ConfigKey {
        key: "server_port",
        category: "system",
        label_ko: "서버 포트",
        label_en: "Server Port",
        description_ko: "서버가 요청을 받는 포트입니다.",
        default_value: None,
        yaml: |config| Some(config.server.port.into()),
    },
    ConfigKey {
        key: "context_compact_percent",
        category: "context",
        label_ko: "컨텍스트 compact 임계값 (%)",
        label_en: "Context Compact Threshold (%)",
        description_ko: "컨텍스트 압축을 시작하는 사용률입니다. 제공자별 값이 있으면 그 값이 우선합니다.",
        default_value: Some("60"),
        yaml: |config| config.runtime.context_compact_percent,
    },
    ConfigKey {
        key: "context_compact_percent_codex",
        category: "context",
        label_ko: "Codex 컨텍스트 compact 임계값 (%)",
        label_en: "Codex Context Compact Threshold (%)",
        description_ko: "Codex 컨텍스트 압축을 시작하는 사용률입니다.",
        default_value: None,
        yaml: |config| config.runtime.context_compact_percent_codex,
    },
    ConfigKey {
        key: "context_compact_percent_claude",
        category: "context",
        label_ko: "Claude 컨텍스트 compact 임계값 (%)",
        label_en: "Claude Context Compact Threshold (%)",
        description_ko: "Claude 컨텍스트 압축을 시작하는 사용률입니다.",
        default_value: None,
        yaml: |config| config.runtime.context_compact_percent_claude,
    },
    ConfigKey {
        key: "context_compact_lower_bound_tokens",
        category: "context",
        label_ko: "컨텍스트 compact 최소 토큰",
        label_en: "Context Compact Lower Bound (tokens)",
        description_ko: "사용률과 함께 적용하는 컨텍스트 압축의 최소 토큰 수입니다.",
        default_value: Some("300000"),
        yaml: |config| config.runtime.context_compact_lower_bound_tokens,
    },
];

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct SettingsConfigEntriesResponse {
    pub entries: Vec<SettingsConfigEntry>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct SettingsConfigEntry {
    pub key: String,
    pub value: Option<String>,
    pub category: String,
    pub label_ko: String,
    pub label_en: String,
    pub description_ko: &'static str,
    #[serde(rename = "default")]
    pub default_value: Option<String>,
    pub baseline: Option<String>,
    pub baseline_source: Option<String>,
    pub override_active: bool,
    pub editable: bool,
    pub restart_behavior: String,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct RuntimeConfigResponse {
    pub current: Map<String, Value>,
    pub defaults: Map<String, Value>,
    pub explicit_keys: Vec<String>,
    pub key_metadata: BTreeMap<&'static str, RuntimeConfigKeyMetadata>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct RuntimeConfigKeyMetadata {
    pub label_ko: &'static str,
}

pub(super) fn config_entries(
    config: &crate::config::Config,
    pg_values: &HashMap<String, String>,
) -> SettingsConfigEntriesResponse {
    let entries = CONFIG_KEYS
        .iter()
        .map(|item| {
            let editable = item.editable();
            let (baseline, source) = item.baseline(config).unzip();
            let stored = pg_values.get(item.key).filter(|_| editable);
            let value = stored.cloned().or_else(|| baseline.clone());
            let restart_behavior = match source {
                _ if !editable => "config-only",
                Some(_) if config.runtime.reset_overrides_on_restart => "reset-to-baseline",
                None if config.runtime.reset_overrides_on_restart => "clear-on-restart",
                Some("yaml") => "reseed-from-yaml",
                _ => "persist-live-override",
            };
            SettingsConfigEntry {
                key: item.key.to_string(),
                override_active: value != baseline,
                value,
                category: item.category.to_string(),
                label_ko: item.label_ko.to_string(),
                label_en: item.label_en.to_string(),
                description_ko: item.description_ko,
                default_value: baseline.clone(),
                baseline,
                baseline_source: source.map(str::to_string),
                editable,
                restart_behavior: restart_behavior.to_string(),
            }
        })
        .collect();
    SettingsConfigEntriesResponse { entries }
}

pub(super) fn runtime_config(
    config: &crate::config::Config,
    saved_raw: Option<&str>,
) -> RuntimeConfigResponse {
    let saved = saved_raw
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_else(|| json!({}));
    let defaults = runtime_config_defaults_map(config);

    let mut current = defaults.clone();
    if let Some(saved_obj) = saved.as_object() {
        for (key, value) in saved_obj {
            if accepts_runtime_value(key, value) {
                current.insert(key.clone(), value.clone());
            }
        }
    }
    let mut explicit_keys = saved
        .as_object()
        .map(explicit_runtime_config_keys)
        .unwrap_or_default()
        .into_iter()
        .collect::<Vec<_>>();
    explicit_keys.sort();

    RuntimeConfigResponse {
        current,
        defaults,
        explicit_keys,
        key_metadata: RUNTIME_KEYS
            .iter()
            .map(|item| {
                let label_ko = item.label_ko;
                (item.key, RuntimeConfigKeyMetadata { label_ko })
            })
            .collect(),
    }
}
