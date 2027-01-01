use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

use serde::Deserialize;

use crate::domain::provider::ProviderKind;
use crate::services::agy_acp::relay::launch::last_model_options;

pub mod auto;
pub(super) mod bounded_cache_file;
mod claude;
pub mod effort;
pub mod effort_capability;
mod entry;
pub mod launch;
pub use entry::ModelCatalogEntry;
use entry::is_safe_model_selector;

pub const DISCORD_SELECT_OPTION_VALUE_LIMIT: usize = 100;

pub const DEFAULT_PICKER_VALUE: &str = "__agentdesk_default__";
pub const AUTO_PICKER_VALUE: &str = "__agentdesk_auto__";

pub fn is_auto_picker_value(raw: &str) -> bool {
    raw == AUTO_PICKER_VALUE
}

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
        ProviderKind::Claude => "기본값, 추천 Claude 모델, 직접 입력한 모델 이름".to_string(),
        ProviderKind::Codex => "기본값, 이 컴퓨터의 Codex 목록, 직접 입력한 모델 이름".to_string(),
        ProviderKind::Antigravity => {
            "기본값, 최근 agy 모델 목록, 직접 입력한 모델 이름".to_string()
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

pub fn selectable_models(provider: &ProviderKind) -> impl Iterator<Item = ModelCatalogEntry> {
    known_models(provider).into_iter().filter(|entry| {
        is_valid_discord_select_option_value(&entry.value)
            && !is_auto_picker_value(&entry.value)
            && !is_default_picker_value(&entry.value)
    })
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum AutoTier {
    Lowest,
    Middle,
    Highest,
}

const AUTO_DIFFICULTIES: [(&str, &str, AutoTier, Option<&str>); 4] = [
    (
        "하",
        "짧은 사실 확인이나 간단한 일상 요청",
        AutoTier::Middle,
        Some("low"),
    ),
    (
        "중",
        "일반 업무, 요약, 범위가 분명한 수정",
        AutoTier::Middle,
        Some("medium"),
    ),
    (
        "상",
        "여러 구성 요소의 분석·구현이나 복잡한 추론",
        AutoTier::Highest,
        Some("high"),
    ),
    (
        "극상",
        "고난도 설계, 원인이 불명확한 장애나 어려운 검증",
        AutoTier::Highest,
        None,
    ),
];
const AUTO_USUAL_DIFFICULTY: &str = AUTO_DIFFICULTIES[1].0;

static AUTO_FAMILIES: [(ProviderKind, AutoTier, &[&str]); 9] = [
    (ProviderKind::Claude, AutoTier::Lowest, &["haiku"]),
    (ProviderKind::Claude, AutoTier::Middle, &["sonnet"]),
    (ProviderKind::Claude, AutoTier::Highest, &["fable"]),
    (ProviderKind::Codex, AutoTier::Lowest, &["luna"]),
    (ProviderKind::Codex, AutoTier::Middle, &["sol"]),
    (ProviderKind::Codex, AutoTier::Highest, &["astra"]),
    (ProviderKind::Antigravity, AutoTier::Lowest, &["helium"]),
    (
        ProviderKind::Antigravity,
        AutoTier::Middle,
        &["carbon", "flash"],
    ),
    (
        ProviderKind::Antigravity,
        AutoTier::Highest,
        &["neon", "pro"],
    ),
];

fn in_auto_tier(provider: &ProviderKind, tier: AutoTier, model: &str) -> bool {
    AUTO_FAMILIES
        .iter()
        .filter(|(company, listed, _)| company == provider && *listed == tier)
        .flat_map(|(_, _, families)| *families)
        .any(|family| {
            model
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|part| part.eq_ignore_ascii_case(family))
        })
}

fn auto_models(provider: &ProviderKind) -> impl Iterator<Item = ModelCatalogEntry> {
    known_models(provider).into_iter().filter(|entry| {
        is_valid_discord_select_option_value(&entry.value)
            && !is_auto_picker_value(&entry.value)
            && !entry.value.trim().is_empty()
            && !entry.value.contains(char::is_control)
            && ![&entry.value, &entry.label].iter().any(|name| {
                let name = name.to_ascii_lowercase();
                AUTO_FAMILIES
                    .iter()
                    .filter(|(_, tier, _)| *tier == AutoTier::Lowest)
                    .flat_map(|(_, _, families)| *families)
                    .any(|family| name.contains(family))
            })
    })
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

pub(super) fn canonical_known_model(provider: &ProviderKind, raw: &str) -> Option<String> {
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
        return Err("모델 이름을 입력해 주세요.".to_string());
    }
    if is_auto_picker_value(trimmed) {
        return Err("오토는 모델 이름이 아니에요. /model에서 오토를 골라 주세요.".into());
    }
    if !is_valid_discord_select_option_value(trimmed) {
        return Err(format!(
            "모델 이름은 {DISCORD_SELECT_OPTION_VALUE_LIMIT}자 이하여야 해요."
        ));
    }

    if let Some(canonical) = canonical_known_model(provider, trimmed) {
        return Ok(canonical);
    }

    if is_safe_model_selector(trimmed) {
        return Ok(trimmed.to_string());
    }

    Err(format!(
        "`{}`은 {}에서 확인할 수 없는 모델이에요.\n{}\n`/model`에서 모델을 골라 주세요.",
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
        assert!(validate_model_input(&ProviderKind::Claude, AUTO_PICKER_VALUE).is_err());
        assert!(!is_default_picker_value(AUTO_PICKER_VALUE));
    }

    #[test]
    fn invariant_model_input_rejects_values_over_discord_option_limit_without_truncating() {
        let valid = format!("provider/{}", "x".repeat(91));
        let invalid = format!("provider/{}", "x".repeat(92));

        assert_eq!(valid.chars().count(), DISCORD_SELECT_OPTION_VALUE_LIMIT);
        let limit = "자 이하여야";
        let invalid_error = validate_model_input(&ProviderKind::Antigravity, &invalid).unwrap_err();
        assert!(invalid_error.contains(limit), "{invalid_error}");
        let valid_error = validate_model_input(&ProviderKind::Antigravity, &valid).unwrap_err();
        assert!(!valid_error.contains(limit), "{valid_error}");
    }
}

pub mod settings {
    use crate::domain::{
        ids::{ChannelId, UserId},
        provider::ProviderKind,
    };
    use crate::services::chat::actions::channel_settings::{
        AFTER_REPLY, Change, NEXT, NO_CHANGE, SettingOutcome, SettingOutcome::*, SettingResult,
        Target, save_failed, unchanged,
    };
    pub(in crate::services::chat) async fn set_model(
        target: Target<'_>,
        value: String,
    ) -> SettingResult {
        let provider = &target.shared.provider;
        if !crate::services::chat::actions::provider_supports_model_override(provider) {
            return (
                Refused,
                "이 채널의 AI는 모델 변경을 지원하지 않아요.".into(),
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
        save.await.unwrap_or_else(|(outcome, error)| match outcome {
            Failed => (Failed, save_failed("모델을", error)),
            _ => (outcome, error.to_string()),
        })
    }

    pub fn validated_model(
        provider: ProviderKind,
        value: String,
    ) -> tokio::task::JoinHandle<Result<String, String>> {
        tokio::task::spawn_blocking(move || {
            crate::services::chat::actions::validate_model_input(&provider, &value)
        })
    }

    pub(in crate::services::chat) async fn save_auto_model_mode(
        data: &crate::services::chat::Data,
        channel: ChannelId,
        user: UserId,
        name: &str,
    ) -> std::io::Result<String> {
        let other = std::io::Error::other::<&str>;
        let selected = data
            .selected_for_command(channel, user, name)
            .await
            .map_err(|error| {
                tracing::warn!(%channel, %error, "auto model provider unavailable");
                other("현재 담당 AI와 사용 권한을 확인해 주세요.")
            })?;
        let shared = &selected.as_ref().unwrap_or(data).shared;
        shared
            .check_settings_owner(&shared.provider, channel)
            .await?;
        let pool = shared
            .pg_pool
            .as_ref()
            .filter(|_| super::auto::available())
            .filter(|_| !crate::services::chat::e2e_control::is_e2e_channel(channel))
            .ok_or_else(|| {
                other("여기서는 오토를 쓸 수 없어요. `/model`에서 모델을 골라 주세요.")
            })?;
        let parent = crate::services::chat::session_runtime::known_thread_parent(channel)
            .unwrap_or(channel.get());
        let changed = crate::db::agents::set_auto_channel_mode(pool, channel.get(), parent, true)
            .await
            .map_err(|error| {
                tracing::warn!(%channel, %error, "auto model save failed");
                other("오토를 저장하지 못했어요. 잠시 뒤 다시 해 주세요.")
            })?;
        Ok(if changed {
            "오토를 저장했어요. 지금 대화는 그대로 이어지고 다음 새 대화부터 AI, 모델과 추론 강도를 골라요."
        } else {
            "이미 오토예요."
        }
        .into())
    }

    pub async fn save_model(
        shared: &std::sync::Arc<crate::services::chat::SharedData>,
        token: &str,
        channel: ChannelId,
        provider: &ProviderKind,
        next: Option<Option<String>>,
    ) -> Result<SettingResult, (SettingOutcome, std::io::Error)> {
        shared
            .check_settings_owner(provider, channel)
            .await
            .map_err(|error| (Refused, error))?;
        if next.is_some() && crate::services::chat::e2e_control::is_e2e_channel(channel) {
            return Ok((
                Refused,
                "E2E 채널의 모델은 채널 설정 파일에서 지정해요.".into(),
            ));
        }
        let Some(model) = next else {
            return Ok((Unchanged, format!("현재 모델을 유지해요. {NO_CHANGE}")));
        };
        if model.as_deref().is_some_and(super::is_auto_picker_value) {
            return Ok((
                Refused,
                "오토는 모델 이름이 아니에요. /model에서 오토를 골라 주세요.".into(),
            ));
        }
        let update =
            crate::services::chat::actions::provider_settings::update_channel_model_override;
        let change = match update(shared, token, channel, provider, model.clone()).await {
            Ok(Some(change)) => change,
            Ok(None) => return Ok((Unchanged, unchanged(model.as_deref().unwrap_or("기본값")))),
            Err(error) if error.kind() == std::io::ErrorKind::InvalidInput => {
                return Err((Refused, error));
            }
            Err(error) => return Err((Failed, error)),
        };
        let saved = model.as_deref();
        let reset = shared
            .overrides
            .model_session_reset_pending
            .contains(&channel);
        let mut notice = Change::Model(saved).saved();
        if change.auto_disabled {
            notice.insert_str(0, "오토를 껐어요. ");
        }
        let next = if crate::services::chat::mailbox_probe::channel_runs_turn(shared, channel).await
        {
            notice.push_str(" 지금 답은 쓰던 모델로 마쳐요.");
            AFTER_REPLY
        } else {
            NEXT
        };
        let timing =
            crate::services::chat::actions::config_channel::session_toggle_reset_line(reset, next);
        notice.push_str(&format!(" {timing}"));
        if change.effort_reset {
            notice.push_str(match saved {
                Some(_) => "\n저장한 추론 강도를 지우고 모델 이름의 등급으로 바꿨어요.",
                None => {
                    "\n기본 모델이 저장한 추론 강도를 지원하지 않아 추론 강도도 기본값으로 되돌렸어요."
                }
            });
        } else if crate::services::chat::models::launch::model_grade_replaces_configured_effort(
            shared, channel, provider,
        )
        .await
        {
            notice.push_str("\n상위 채널이나 설정 파일의 추론 강도 대신 모델 이름의 등급을 써요.");
        }
        Ok((Deferred, notice))
    }
}
