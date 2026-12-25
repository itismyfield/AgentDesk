use super::super::effort_capability::{DEFAULT_EFFORT, for_model};
use super::provider_settings::{ProviderSettingsExt, session_endpoint};
use super::*;
use crate::services::discord::model_catalog::effort::LEVELS as EFFORT_LEVELS;
use std::io;

/// The channel's session name and the folder its next launch starts in.
pub(super) async fn session_facts(
    shared: &Arc<SharedData>,
    channel: serenity::ChannelId,
) -> (Option<String>, Option<std::path::PathBuf>) {
    let core = shared.core.lock().await;
    let session = core.sessions.get(&channel);
    (
        session.and_then(|session| session.channel_name.clone()),
        session.and_then(|session| session.current_path.as_deref().map(Into::into)),
    )
}

pub(super) fn model_for_write(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: serenity::ChannelId,
    channel_name: Option<&str>,
    explicit: Option<&str>,
) -> Option<String> {
    let role = resolve_role_binding(&SettingsChannel::of(channel, channel_name))
        .and_then(|binding| binding.model);
    let inherited = inherited_settings_parent(channel)
        .map(|(parent, _)| parent)
        .filter(|parent| !ignores_saved_settings(channel, Some(*parent)))
        .and_then(|parent| Some(shared.overrides.model_overrides.get(&parent)?.clone()));
    let saved = explicit.or(inherited.as_deref());
    let (model, source) = resolve_effective_model(saved, role.as_deref());
    runtime_model_for_turn(provider, &model, source)
}

pub(super) fn check_saved_model(
    settings: &super::super::super::DiscordBotSettings,
    channel: serenity::ChannelId,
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
            io::Error::other(format!(
                "{level}가 저장된 채널의 모델을 바꾸지 않았습니다: {reason}"
            ))
        })?;
    }
    Ok(false)
}

#[cfg(test)]
pub(in crate::services::discord) async fn channel_model_and_effort(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: serenity::ChannelId,
) -> (Option<String>, Option<String>) {
    channel_launch_settings(shared, channel)
        .await
        .model_and_effort(provider)
        .await
}

pub(in crate::services::discord) async fn channel_effort_level(
    settings: ChannelLaunchSettings,
    provider: &ProviderKind,
    model: Option<&str>,
) -> Option<String> {
    let ChannelLaunchSettings {
        channel,
        saved_effort,
        yaml_effort,
        model_outranks_effort,
        ..
    } = settings;
    if model_outranks_effort && model_grade(provider, model).is_some() {
        return None;
    }
    let mut levels = [saved_effort, yaml_effort]
        .into_iter()
        .flatten()
        .filter(|level| EFFORT_LEVELS.contains(&level.as_str()))
        .peekable();
    levels.peek()?;
    let model = model.map(str::to_owned);
    let provider = provider.clone();
    let capability =
        tokio::task::spawn_blocking(move || for_model(&provider, model.as_deref(), channel, None))
            .await
            .ok();
    levels.find(|level| {
        let lacks = capability.as_ref().is_some_and(|caps| caps.lacks(level));
        if lacks {
            tracing::warn!(channel_id = channel.get(), %level, "channel effort unsupported by launch model");
        }
        !lacks
    })
}

async fn check_entry(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: serenity::ChannelId,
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

/// Reads what `/effort` takes on this channel, the one answer behind its suggestions and its
/// command. The read may run the provider CLI, so it stays off the async workers.
async fn read_entry_capability<T: Send + 'static>(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: serenity::ChannelId,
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

/// The levels `/effort` suggests for what has been typed so far.
pub(in crate::services::discord) async fn effort_entry_choices(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: serenity::ChannelId,
    typed: &str,
) -> Vec<String> {
    let prefix = typed.trim().to_lowercase();
    let read =
        move |capability: &super::super::effort_capability::Capability| capability.choices(&prefix);
    read_entry_capability(shared, provider, channel, read)
        .await
        .unwrap_or_default()
}

/// The canonical level for what `/effort` was given, if this channel takes it now.
pub(in crate::services::discord) async fn validate_effort_entry(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: serenity::ChannelId,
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

pub(in crate::services::discord) async fn update_channel_effort(
    shared: &Arc<SharedData>,
    token: &str,
    channel: serenity::ChannelId,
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
