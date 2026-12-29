use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

use serde::Deserialize;

use crate::domain::provider::ProviderKind;
use crate::services::agy_acp::relay::launch::last_model_options;

mod bounded_cache_file;
mod claude;
pub mod effort;
pub mod effort_capability;
mod entry;
pub mod launch;
pub use entry::ModelCatalogEntry;
use entry::is_safe_model_selector;

pub const DISCORD_SELECT_OPTION_VALUE_LIMIT: usize = 100;

pub const DEFAULT_PICKER_VALUE: &str = "__agentdesk_default__";

pub fn is_default_picker_value(raw: &str) -> bool {
    raw == DEFAULT_PICKER_VALUE
}

pub const SOURCE_RUNTIME_OVERRIDE: &str = "runtime override";
pub const SOURCE_ROLE_MAP: &str = "role-map";
pub const SOURCE_PROVIDER_DEFAULT: &str = "provider default";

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

pub fn provider_supports_model_override(provider: &ProviderKind) -> bool {
    provider.is_supported()
}

pub fn model_hint(provider: &ProviderKind) -> String {
    match provider {
        ProviderKind::Claude => "default + curated Claude models + custom model id".to_string(),
        ProviderKind::Codex => {
            "default + models resolved from local Codex catalog + custom model id".to_string()
        }
        ProviderKind::Antigravity => {
            "default + models last advertised by agy + custom model id".to_string()
        }
        ProviderKind::Unsupported(_) => "모델 이름 또는 default".to_string(),
    }
}

pub fn known_models(provider: &ProviderKind) -> Vec<ModelCatalogEntry> {
    match provider {
        ProviderKind::Claude => claude::resolved_models(),
        ProviderKind::Codex => build_codex_model_catalog(),
        ProviderKind::Antigravity => crate::config::runtime_root()
            .and_then(|root| last_model_options(&root, None))
            .iter()
            .flat_map(|options| options.listed())
            .map(|(id, name)| ModelCatalogEntry::owned(id.clone(), name.clone(), id.clone()))
            .collect(),
        ProviderKind::Unsupported(_) => Vec::new(),
    }
}

pub fn record_current_claude_model_answer(
    models: &dashmap::DashMap<crate::domain::ids::ChannelId, String>,
    channel: crate::domain::ids::ChannelId,
    selector: &str,
    answer: &serde_json::Value,
) {
    if let Some(current) = models.get(&channel)
        && current.as_str() == selector
    {
        claude::record_claude_model_observation(selector, answer);
    }
}
#[cfg(any(test, feature = "test-support"))]
pub use claude::with_test_claude_catalog_sources;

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

pub fn is_valid_discord_select_option_value(raw: &str) -> bool {
    !raw.is_empty() && raw.chars().count() <= DISCORD_SELECT_OPTION_VALUE_LIMIT
}

pub fn validate_model_input(provider: &ProviderKind, raw: &str) -> Result<String, String> {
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

pub(in crate::services::discord) mod settings {
    use crate::domain::{ids::ChannelId, provider::ProviderKind};
    use crate::services::discord::commands::channel_settings::{
        SettingOutcome, SettingOutcome::*, SettingResult, Target,
    };
    pub(in crate::services::discord) async fn set_model(
        target: Target<'_>,
        value: String,
    ) -> SettingResult {
        let provider = &target.shared.provider;
        if !crate::services::discord::commands::provider_supports_model_override(provider) {
            return (
                Refused,
                "Model override is unavailable for this channel’s provider.".into(),
            );
        }
        let model = if value.trim() == "default" {
            None
        } else {
            match validated_model(provider.clone(), value).await {
                Ok(Ok(model)) => Some(model),
                Ok(Err(reason)) => return (Refused, reason),
                Err(error) => return (Failed, error.to_string()),
            }
        };
        let save = save_model(
            target.shared,
            target.token,
            target.channel,
            provider,
            Some(model),
        );
        save.await
            .unwrap_or_else(|(outcome, error)| (outcome, error.to_string()))
    }

    pub(in crate::services::discord) fn validated_model(
        provider: ProviderKind,
        value: String,
    ) -> tokio::task::JoinHandle<Result<String, String>> {
        tokio::task::spawn_blocking(move || {
            crate::services::discord::commands::validate_model_input(&provider, &value)
        })
    }

    pub(in crate::services::discord) async fn save_model(
        shared: &std::sync::Arc<crate::services::discord::SharedData>,
        token: &str,
        channel: ChannelId,
        provider: &ProviderKind,
        next: Option<Option<String>>,
    ) -> Result<SettingResult, (SettingOutcome, std::io::Error)> {
        shared
            .check_settings_owner(provider, channel)
            .await
            .map_err(|error| (Refused, error))?;
        if next.is_some() && crate::services::discord::e2e_control::is_e2e_channel(channel) {
            return Ok((
                Refused,
                "E2E 채널의 모델은 채널 설정 파일에서 지정합니다.".into(),
            ));
        }
        let Some(model) = next else {
            return Ok((Unchanged, model_picker_no_change_notice()));
        };
        let update = crate::services::discord::commands::config::provider_settings::update_channel_model_override;
        let change = match update(shared, token, channel, provider, model.clone()).await {
            Ok(Some(change)) => change,
            Ok(None) => return Ok((Unchanged, model_picker_no_change_notice())),
            Err(error) if error.kind() == std::io::ErrorKind::InvalidInput => {
                return Err((Refused, error));
            }
            Err(error) => return Err((Failed, error)),
        };
        let saved = model.as_deref();
        let key = channel.get().to_string();
        let relaunch = shared
            .settings
            .read()
            .await
            .channel_relaunch_pending
            .contains(&key);
        let relayed = crate::services::session_host::surface_policy::uses_relay;
        let mut notice = model_picker_change_notice(
            (provider, relayed(provider, channel.get())),
            saved,
            relaunch,
            shared
                .overrides
                .model_session_reset_pending
                .contains(&channel),
        );
        if change.effort_reset {
        notice.push_str(match saved {
            Some(_) => "\n저장된 effort를 지우고 effort도 모델 이름의 등급으로 바꿨습니다.",
            None => "\n기본 모델이 저장된 effort를 지원하지 않아 effort도 기본값으로 되돌렸습니다.",
        });
    } else if crate::services::discord::model_catalog::launch::model_grade_replaces_configured_effort(
        shared, channel, provider,
    )
    .await
    {
        notice.push_str("\n상위 채널이나 설정 파일의 effort 대신 모델 이름의 등급으로 실행합니다.");
    }
        Ok((Deferred, notice))
    }

    fn model_picker_change_notice(
        (provider, relayed): (&crate::domain::provider::ProviderKind, bool),
        saved: Option<&str>,
        relaunch: bool,
        reset_pending: bool,
    ) -> String {
        if relayed && !reset_pending {
            return format!("{} 다음 턴부터 적용됩니다.", model_picker_saved(saved));
        }
        let mut notice = if relaunch {
            let model = saved.map_or_else(|| "기본값".to_string(), |model| format!("`{model}`"));
            format!(
                "모델 설정을 {model}(으)로 저장했습니다. 다음 새 턴 시작 때 같은 세션에 적용하고, 실행 중에 바꿀 수 없으면 TUI를 재기동합니다(맥락 유지, 수 초). 진행 중인 턴에 합류하는 메시지는 기존 모델로 처리됩니다."
            )
        } else {
            let session_note = if reset_pending {
                "다음 사용자 턴 시작 전 세션 리셋이 필요합니다(맥락 소실). 리셋 후 새 세션에 반영됩니다."
            } else {
                "현재 대화는 유지됩니다. 저장한 모델은 TUI를 다시 띄우거나 새 세션을 시작할 때 적용됩니다."
            };
            format!("{} {session_note}", model_picker_saved(saved))
        };
        if (relaunch || !reset_pending) && provider.supports_resume() {
            notice.push_str(
                " 기존 세션 ID가 있으면 `/restart`로 대화를 유지한 채 바로 적용할 수 있습니다.",
            );
        }
        notice
    }

    fn model_picker_saved(saved_model: Option<&str>) -> String {
        match saved_model {
            Some(model) => format!("모델 설정을 `{model}`로 저장했습니다."),
            None => "모델 설정을 기본값으로 저장했습니다.".to_string(),
        }
    }

    fn model_picker_no_change_notice() -> String {
        "변경 사항이 없습니다. 현재 모델 설정을 유지합니다.".to_string()
    }
}
