use super::effort_capability::{DEFAULT_EFFORT, for_model};
use super::provider_settings::session_endpoint;
use crate::domain::provider::ProviderKind;
use crate::services::chat::SharedData;
use crate::services::chat::models::effort::LEVELS as EFFORT_LEVELS;
#[cfg(any(test, feature = "test-support"))]
use crate::services::chat::models::launch::channel_launch_settings;
use crate::services::chat::models::launch::resolve_model_for_turn;
pub use crate::services::chat::models::launch::{model_for_write, session_facts};
use std::io;
use std::sync::Arc;

pub fn check_saved_model(
    settings: &crate::services::chat::DiscordBotSettings,
    channel: crate::domain::ids::ChannelId,
    provider: &ProviderKind,
    (model, cwd): (Option<&str>, Option<&std::path::Path>),
    resetting: bool,
) -> io::Result<bool> {
    let entry = provider.descriptor().ok();
    if !resetting
        && entry.is_some_and(|entry| entry.model_catalog_excludes_unknown)
        && let Some(model) = model
        && let Ok(home) = super::effort_capability::launch_home(provider, channel)
        && crate::services::chat::models::effort::codex_excludes(model, home.as_deref())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "이 계정의 {} 목록에 없는 모델이에요. /model에서 다시 골라 주세요.",
                provider.display_name()
            ),
        ));
    }
    let Some(level) = settings
        .channel_effort_levels
        .get(&channel.to_string())
        .filter(|level| EFFORT_LEVELS.contains(&level.as_str()))
    else {
        return Ok(false);
    };
    let capability = for_model(provider, model, channel, cwd);
    if resetting {
        return Ok(matches!(capability.compatible(level), Ok(false)));
    }
    if level == "ultra" || entry.is_some_and(|entry| entry.effort_spec.verify_on_model_change) {
        capability.supports(level).map_err(|reason| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("저장한 추론 강도(`{level}`) 때문에 모델을 바꾸지 않았어요. {reason}"),
            )
        })?;
    }
    Ok(false)
}

#[cfg(any(test, feature = "test-support"))]
pub async fn channel_model_and_effort(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
) -> (Option<String>, Option<String>) {
    channel_launch_settings(shared, channel)
        .await
        .model_and_effort(provider)
        .await
}

async fn check_entry(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
) -> io::Result<()> {
    shared.check_settings_owner(provider, channel).await?;
    let hosted = provider.supports_tui_hosting();
    if !hosted || session_endpoint(shared, provider, channel).await.is_some() {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "`/effort`는 세션 호스트가 있는 {} TUI 채널에서만 저장할 수 있어요.",
        provider.display_name()
    )))
}

async fn read_entry_capability<T: Send + 'static>(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
    read: impl FnOnce(&super::effort_capability::Capability) -> T + Send + 'static,
) -> Result<T, String> {
    check_entry(shared, provider, channel)
        .await
        .map_err(|err| err.to_string())?;
    let model = resolve_model_for_turn(shared, channel, provider).await;
    let (_, cwd) = session_facts(shared, channel).await;

    let provider = provider.clone();
    tokio::task::spawn_blocking(move || {
        let capability = for_model(&provider, model.as_deref(), channel, cwd.as_deref());
        read(&capability)
    })
    .await
    .map_err(|_| "추론 강도 지원 확인이 중단됐어요. 다시 시도해 주세요.".to_owned())
}

pub async fn effort_entry_choices(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
    typed: &str,
) -> Vec<String> {
    let prefix = typed.trim().to_lowercase();
    let read = move |capability: &super::effort_capability::Capability| capability.choices(&prefix);
    read_entry_capability(shared, provider, channel, read)
        .await
        .unwrap_or_default()
}

pub async fn validate_effort_entry(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
    given: &str,
) -> Result<&'static str, String> {
    if given.trim() == DEFAULT_EFFORT {
        check_entry(shared, provider, channel)
            .await
            .map_err(|err| err.to_string())?;
        return Ok(DEFAULT_EFFORT);
    }
    let level = EFFORT_LEVELS
        .into_iter()
        .find(|level| *level == given.trim())
        .ok_or("알 수 없는 추론 강도예요. 자동완성 선택지에서 골라 주세요.")?;
    read_entry_capability(shared, provider, channel, move |capability| {
        capability.supports(level)
    })
    .await??;
    Ok(level)
}

pub async fn update_channel_effort(
    shared: &Arc<SharedData>,
    token: &str,
    channel: crate::domain::ids::ChannelId,
    provider: &ProviderKind,
    level: &str,
) -> io::Result<bool> {
    check_entry(shared, provider, channel).await?;
    let (name, cwd) = session_facts(shared, channel).await;
    let inherited = shared.inherited_overrides(channel).await.0;
    let mut settings = shared.settings.write().await;
    let key = channel.to_string();
    let mut candidate = settings.clone();
    if level == DEFAULT_EFFORT {
        if candidate.channel_effort_levels.remove(&key).is_none() {
            return Ok(false);
        }
    } else {
        if !EFFORT_LEVELS.contains(&level) {
            return Err(io::Error::other(
                super::channel_settings::notices::unsupported_effort(level),
            ));
        }
        let explicit = shared
            .overrides
            .model_overrides
            .get(&channel)
            .map(|value| value.clone());
        let model = model_for_write(
            provider,
            channel,
            name.as_deref(),
            explicit.as_deref().or(inherited.as_deref()),
        );
        for_model(provider, model.as_deref(), channel, cwd.as_deref())
            .supports(level)
            .map_err(io::Error::other)?;
        if candidate
            .channel_effort_levels
            .insert(key, level.to_string())
            .as_deref()
            == Some(level)
        {
            return Ok(false);
        }
    }
    candidate.try_save_bot_settings(token)?;
    *settings = candidate;
    drop(settings);
    shared.resume_after_settings(channel).await;
    Ok(true)
}
