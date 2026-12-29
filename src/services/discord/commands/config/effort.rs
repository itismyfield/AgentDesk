use super::super::effort_capability::{DEFAULT_EFFORT, for_model};
use super::provider_settings::session_endpoint;
use crate::domain::provider::ProviderKind;
use crate::services::discord::SharedData;
use crate::services::discord::model_catalog::effort::LEVELS as EFFORT_LEVELS;
#[cfg(any(test, feature = "test-support"))]
use crate::services::discord::model_catalog::launch::channel_launch_settings;
use crate::services::discord::model_catalog::launch::resolve_model_for_turn;
pub use crate::services::discord::model_catalog::launch::{model_for_write, session_facts};
use std::io;
use std::sync::Arc;

pub fn check_saved_model(
    settings: &super::super::super::DiscordBotSettings,
    channel: crate::domain::ids::ChannelId,
    provider: &ProviderKind,
    (model, cwd): (Option<&str>, Option<&std::path::Path>),
    resetting: bool,
) -> io::Result<bool> {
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
    if level == "ultra" || matches!(provider, ProviderKind::Codex) {
        capability.supports(level).map_err(|reason| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("저장된 effort(`{level}`) 때문에 모델을 바꾸지 않았습니다: {reason}"),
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
        "/effort는 세션 호스트가 있는 {} TUI 채널에서만 저장할 수 있습니다.",
        provider.display_name()
    )))
}

async fn read_entry_capability<T: Send + 'static>(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
    read: impl FnOnce(&super::super::effort_capability::Capability) -> T + Send + 'static,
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
    .map_err(|error| format!("effort 지원 확인이 중단됐습니다: {error}"))
}

pub async fn effort_entry_choices(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
    typed: &str,
) -> Vec<String> {
    let prefix = typed.trim().to_lowercase();
    let read =
        move |capability: &super::super::effort_capability::Capability| capability.choices(&prefix);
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
        .ok_or("알 수 없는 effort 값입니다. 자동완성 선택지에서 골라 주세요.")?;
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
    let mut settings = shared.settings.write().await;
    let key = channel.to_string();
    let mut candidate = settings.clone();
    if level == DEFAULT_EFFORT {
        if candidate.channel_effort_levels.remove(&key).is_none() {
            return Ok(false);
        }
    } else {
        if !EFFORT_LEVELS.contains(&level) {
            return Err(io::Error::other(format!(
                "지원하지 않는 effort 값입니다: {level}"
            )));
        }
        let explicit = shared
            .overrides
            .model_overrides
            .get(&channel)
            .map(|value| value.clone());
        let model = model_for_write(
            shared,
            provider,
            channel,
            name.as_deref(),
            explicit.as_deref(),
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
    Ok(true)
}
