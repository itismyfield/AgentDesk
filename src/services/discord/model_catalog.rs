use std::borrow::Cow;
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

use serde::Deserialize;

use crate::services::provider::ProviderKind;

mod agy;
mod bounded_cache_file;
mod claude;
pub(in crate::services::discord) mod effort;

pub(crate) const DISCORD_SELECT_OPTION_VALUE_LIMIT: usize = 100;

/// Sentinel value stored in the picker's pending state when the user selects "Default".
/// Callers use `is_default_picker_value()` rather than comparing this directly.
pub(in crate::services::discord) const DEFAULT_PICKER_VALUE: &str = "__agentdesk_default__";

pub(in crate::services::discord) fn is_default_picker_value(raw: &str) -> bool {
    raw == DEFAULT_PICKER_VALUE
}

/// Source labels used in `EffectiveModelSnapshot` and display functions.
pub(in crate::services::discord) const SOURCE_RUNTIME_OVERRIDE: &str = "runtime override";
pub(in crate::services::discord) const SOURCE_DISPATCH_ROLE: &str = "dispatch role override";
pub(in crate::services::discord) const SOURCE_ROLE_MAP: &str = "role-map";
pub(in crate::services::discord) const SOURCE_PROVIDER_DEFAULT: &str = "provider default";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ModelCatalogEntry {
    pub value: Cow<'static, str>,
    pub label: Cow<'static, str>,
    pub description: Cow<'static, str>,
}

impl ModelCatalogEntry {
    pub(super) fn owned(value: String, label: String, description: String) -> Self {
        Self {
            value: Cow::Owned(value),
            label: Cow::Owned(label),
            description: Cow::Owned(description),
        }
    }
}

static CODEX_MODEL_CATALOG_DYNAMIC: OnceLock<Mutex<FileBackedCatalogCache>> = OnceLock::new();

#[derive(Clone, Debug, Eq, PartialEq)]
struct FileBackedCatalogCacheKey {
    path: PathBuf,
    modified_secs: u64,
    modified_nanos: u32,
    len: u64,
}

#[derive(Clone, Debug, Default)]
struct FileBackedCatalogCache {
    key: Option<FileBackedCatalogCacheKey>,
    entries: Vec<ModelCatalogEntry>,
}

#[derive(Debug, Deserialize)]
struct CodexModelsCache {
    models: Vec<CodexModelsCacheEntry>,
}

#[derive(Debug, Deserialize)]
struct CodexModelsCacheEntry {
    slug: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    visibility: Option<String>,
}

fn codex_model_cache_path() -> Option<PathBuf> {
    model_catalog_home_dir().map(|home| home.join(".codex").join("models_cache.json"))
}

fn codex_visibility_allows_picker(visibility: Option<&str>) -> bool {
    match visibility {
        Some(raw) => raw.eq_ignore_ascii_case("list"),
        None => true,
    }
}

fn file_backed_catalog_cache_key(path: PathBuf) -> Option<FileBackedCatalogCacheKey> {
    let metadata = fs::metadata(&path).ok()?;
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .unwrap_or(Duration::ZERO);
    Some(FileBackedCatalogCacheKey {
        path,
        modified_secs: modified.as_secs(),
        modified_nanos: modified.subsec_nanos(),
        len: metadata.len(),
    })
}

fn build_codex_model_catalog() -> Vec<ModelCatalogEntry> {
    let Some(cache_key) = codex_model_cache_path().and_then(file_backed_catalog_cache_key) else {
        return Vec::new();
    };

    let cache_cell = CODEX_MODEL_CATALOG_DYNAMIC.get_or_init(Mutex::default);
    if let Ok(cached) = cache_cell.lock() {
        if cached.key.as_ref() == Some(&cache_key) {
            return cached.entries.clone();
        }
    }

    let entries = fs::read_to_string(&cache_key.path)
        .ok()
        .and_then(|raw| build_codex_model_catalog_from_cache(&raw))
        .unwrap_or_default();

    if let Ok(mut cached) = cache_cell.lock() {
        cached.key = Some(cache_key);
        cached.entries = entries.clone();
    }

    entries
}

fn build_codex_model_catalog_from_cache(raw: &str) -> Option<Vec<ModelCatalogEntry>> {
    let parsed: CodexModelsCache = serde_json::from_str(raw).ok()?;
    let mut seen = HashSet::new();
    let mut entries = Vec::new();

    for model in parsed.models {
        if model.slug.trim().is_empty() {
            continue;
        }
        if !codex_visibility_allows_picker(model.visibility.as_deref()) {
            continue;
        }
        if !seen.insert(model.slug.to_ascii_lowercase()) {
            continue;
        }
        let label = if model.display_name.trim().is_empty() {
            model.slug.clone()
        } else {
            model.display_name
        };
        let description = model
            .description
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| model.slug.clone());
        entries.push(ModelCatalogEntry::owned(model.slug, label, description));
    }

    Some(entries)
}

const CODEX_MODEL_ALIASES: &[(&str, &str)] = &[
    ("gpt-5-codex", "gpt-5-codex"),
    ("o3", "o3"),
    ("o4-mini", "o4-mini"),
];

fn model_catalog_home_dir() -> Option<PathBuf> {
    dirs::home_dir()
}

pub(in crate::services::discord) fn provider_supports_model_override(
    provider: &ProviderKind,
) -> bool {
    provider.is_supported()
}

pub(in crate::services::discord) fn model_hint(provider: &ProviderKind) -> String {
    match provider {
        ProviderKind::Claude => "default + curated Claude models + custom model id".to_string(),
        ProviderKind::Codex => {
            "default + models resolved from local Codex catalog + custom model id".to_string()
        }
        ProviderKind::Antigravity => {
            "default + models listed by `agy models` + custom model id".to_string()
        }
        ProviderKind::Unsupported(_) => "모델 이름 또는 default".to_string(),
    }
}

pub(crate) fn known_models(provider: &ProviderKind) -> Vec<ModelCatalogEntry> {
    match provider {
        ProviderKind::Claude => claude::resolved_models(),
        ProviderKind::Codex => build_codex_model_catalog(),
        ProviderKind::Antigravity => agy::resolved_models()
            .into_iter()
            .filter(|(value, _)| is_safe_model_selector(value))
            .map(|(value, name)| ModelCatalogEntry::owned(value.clone(), name, value))
            .collect(),
        ProviderKind::Unsupported(_) => Vec::new(),
    }
}

pub(in crate::services::discord) use agy::supported_efforts as agy_supported_efforts;

pub(in crate::services::discord) async fn load_known_models(provider: &ProviderKind) {
    let provider = provider.clone();
    let _ = tokio::task::spawn_blocking(move || known_models(&provider)).await;
}

pub(in crate::services::discord) fn record_current_claude_model_answer(
    models: &dashmap::DashMap<poise::serenity_prelude::ChannelId, String>,
    channel: poise::serenity_prelude::ChannelId,
    selector: &str,
    answer: &serde_json::Value,
) {
    if let Some(current) = models.get(&channel)
        && current.as_str() == selector
    {
        claude::record_claude_model_observation(selector, answer);
    }
}
#[cfg(test)]
pub(in crate::services::discord) use claude::with_test_claude_catalog_sources;

fn model_aliases(provider: &ProviderKind) -> &'static [(&'static str, &'static str)] {
    match provider {
        ProviderKind::Codex => CODEX_MODEL_ALIASES,
        ProviderKind::Claude | ProviderKind::Antigravity => &[],
        ProviderKind::Unsupported(_) => &[],
    }
}

fn canonical_known_model(provider: &ProviderKind, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    for entry in known_models(provider) {
        if entry.value.eq_ignore_ascii_case(trimmed) {
            return Some(entry.value.into_owned());
        }
    }

    model_aliases(provider)
        .iter()
        .find(|(alias, _)| alias.eq_ignore_ascii_case(trimmed))
        .map(|(_, canonical)| (*canonical).to_string())
}

fn is_safe_model_selector(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 64
        && trimmed.is_ascii()
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']'))
}

pub(crate) fn is_valid_discord_select_option_value(raw: &str) -> bool {
    !raw.is_empty() && raw.chars().count() <= DISCORD_SELECT_OPTION_VALUE_LIMIT
}

pub(in crate::services::discord) fn validate_model_input(
    provider: &ProviderKind,
    raw: &str,
) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Model name cannot be empty.".to_string());
    }
    if !is_valid_discord_select_option_value(trimmed) {
        return Err(format!(
            "Model name cannot exceed {DISCORD_SELECT_OPTION_VALUE_LIMIT} characters."
        ));
    }

    if let Some(canonical) = canonical_known_model(provider, trimmed) {
        return Ok(canonical);
    }

    if is_safe_model_selector(trimmed) {
        return Ok(trimmed.to_string());
    }

    Err(format!(
        "Unrecognized model `{}` for {}.\n{}\nUse `/model` to open the interactive picker.",
        trimmed,
        provider.display_name(),
        model_hint(provider)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invariant_claude_model_alias_validation_preserves_runtime_selector() {
        for selector in ["fable", "opus", "sonnet", "haiku"] {
            assert_eq!(
                validate_model_input(&ProviderKind::Claude, selector).unwrap(),
                selector
            );
        }
    }

    #[test]
    fn invariant_claude_model_selector_validation_is_ascii_and_bounded() {
        assert!(validate_model_input(&ProviderKind::Claude, &"a".repeat(64)).is_ok());
        assert!(validate_model_input(&ProviderKind::Claude, &"a".repeat(65)).is_err());
        assert!(validate_model_input(&ProviderKind::Claude, "claude/unsafe").is_err());
        assert!(validate_model_input(&ProviderKind::Claude, "클로드").is_err());
    }

    #[test]
    fn invariant_model_input_rejects_values_over_discord_option_limit_without_truncating() {
        let valid = format!("provider/{}", "x".repeat(91));
        let invalid = format!("provider/{}", "x".repeat(92));

        assert_eq!(valid.chars().count(), DISCORD_SELECT_OPTION_VALUE_LIMIT);
        let limit = "cannot exceed";
        let invalid_error = validate_model_input(&ProviderKind::Antigravity, &invalid).unwrap_err();
        assert!(invalid_error.contains(limit), "{invalid_error}");
        let valid_error = validate_model_input(&ProviderKind::Antigravity, &valid).unwrap_err();
        assert!(!valid_error.contains(limit), "{valid_error}");
    }
}
