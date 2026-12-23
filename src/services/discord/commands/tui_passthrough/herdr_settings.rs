//! Provider settings given to the channel's running session through its own host.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use poise::serenity_prelude::ChannelId;

use super::super::config::provider_settings::ProviderSettingsExt;
use super::SharedData;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLookup, HostedLookupKey, HostedRecord, HostedState,
    load_hosted_execution_pg,
};
use crate::services::provider::ProviderKind;
use crate::services::session_host::{
    HostError, HostSessionRef, LiveSetting, SettingApplied, SettingRequest, registry,
};

tokio::task_local! {
    pub(super) static COMMAND_WAIT: Duration;
}

pub(super) fn command_wait() -> Duration {
    COMMAND_WAIT
        .try_with(|&timeout| timeout)
        .unwrap_or(Duration::from_secs(45))
}

type Target = (HostedExecution, String, String);

async fn recorded(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
) -> HostedLookup {
    let Some(pool) = shared.pg_pool.as_ref() else {
        return HostedLookup::Unknown("pane 소유 기록 DB 없음".into());
    };
    let identity = CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: &shared.token_hash,
        channel_id: &channel.get().to_string(),
    };
    let provider = provider.as_str();
    load_hosted_execution_pg(pool, HostedLookupKey::Canonical { provider, identity }).await
}

pub(in crate::services::discord::commands) async fn dormant(
    shared: &SharedData,
    channel: ChannelId,
) -> bool {
    let provider = ProviderKind::Claude;
    match (
        recorded(shared, &provider, channel).await,
        shared.pg_pool.as_ref(),
    ) {
        (HostedLookup::Missing, _) => true,
        (HostedLookup::Found(row), Some(pool)) if matches!(row.record, HostedRecord::Known(_)) => {
            use crate::services::turn_host::{ExecutionMode, session_start_is_cold};
            let (key, mode) = (row.session_key(), ExecutionMode::Interactive);
            session_start_is_cold(pool, &provider, channel.get(), key, mode).await
        }
        _ => false,
    }
}

async fn identity(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Result<(String, String, String), String> {
    let loaded = {
        let core = shared.core.lock().await;
        core.sessions
            .get(&channel)
            .filter(|session| session.session_id.is_some() || session.current_path.is_some())
            .map(|session| {
                (
                    session.session_id.clone(),
                    session.current_path.clone(),
                    session.channel_name.clone(),
                )
            })
    };
    let (native, cwd, name) = match loaded {
        Some(loaded) => loaded,
        None => recorded_identity(shared, provider, channel).await?,
    };
    Ok((
        native.ok_or("pane session_id 없음")?,
        cwd.ok_or("채널 cwd 없음")?,
        name.ok_or("pane logical key 없음")?,
    ))
}

async fn recorded_identity(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Result<(Option<String>, Option<String>, Option<String>), String> {
    let missing = "live pane 세션 없음";
    let pool = shared.pg_pool.as_ref().ok_or(missing)?;
    let HostedLookup::Found(row) = recorded(shared, provider, channel).await else {
        return Err(missing.into());
    };
    let HostedRecord::Known(record) = &row.record else {
        return Err(missing.into());
    };
    let ids = row
        .provider_session_ids(pool)
        .await
        .map_err(|e| format!("pane 실행 메타데이터: {e}"))?
        .ok_or(missing)?;
    let parse = crate::services::provider::parse_provider_and_channel_from_tmux_name;
    let name = parse(&record.owner.logical_key).map(|(_, name)| name);
    Ok((ids.claude_session_id, ids.cwd, name))
}

async fn target(shared: &SharedData, channel: ChannelId) -> Result<Target, String> {
    target_at(shared, &ProviderKind::Claude, channel, None).await
}

pub(super) async fn target_at(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    endpoint: Option<(&str, &str)>,
) -> Result<Target, String> {
    shared
        .check_settings_owner(provider, channel)
        .await
        .map_err(|e| e.to_string())?;
    let (native, cwd, name) = identity(shared, provider, channel).await?;
    let logical = provider.build_tmux_session_name(&name);
    let pool = shared.pg_pool.as_ref().ok_or("pane 소유 기록 DB 없음")?;
    let lookup = crate::services::discord::host_key_derivation::derive_hosted_lookup(
        pool,
        std::slice::from_ref(&shared.token_hash),
        provider,
        channel.get(),
        &logical,
    )
    .await;
    let HostedLookup::Found(found) = lookup else {
        return Err("채널 소유 pane 조회 실패".into());
    };
    let HostedRecord::Known(ref record) = found.record else {
        return Err("pane 실행 기록 미확인".into());
    };
    let owner = &record.owner;
    if record.state != HostedState::Bound
        || owner.provider != provider.as_str()
        || owner.discord_token_hash != shared.token_hash
        || owner.channel_id != channel.get().to_string()
        || owner.logical_key != logical
    {
        return Err("채널 소유 Bound pane 불일치".into());
    }
    if let Some((key, node)) = endpoint
        && (owner.owner_node != node
            || record.location.as_ref().is_none_or(|location| {
                location.endpoint_config_key != key || location.execution_node != node
            }))
    {
        return Err("채널의 현재 pane endpoint 불일치".into());
    }
    let role = shared
        .dispatch
        .role_overrides
        .get(&channel)
        .map_or(channel, |v| *v);
    let agent = crate::services::discord::settings::resolve_role_binding(role, Some(&name))
        .map(|b| b.role_id)
        .or(shared.settings.read().await.agent.clone());
    let metadata: (Option<String>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT cwd, agent_id, claude_session_id FROM sessions WHERE id = $1 AND hosted_execution = $2 AND provider = $3",
    )
    .bind(found.session_id())
    .bind(serde_json::to_value(record).map_err(|e| e.to_string())?)
    .bind(provider.as_str())
    .fetch_one(pool)
    .await
    .map_err(|e| format!("pane 실행 메타데이터: {e}"))?;
    if metadata != (Some(cwd.clone()), agent, Some(native.clone()))
        || registry::working_dir(record).as_deref() != Some(std::path::Path::new(&cwd))
    {
        return Err("pane cwd·agent·session_id가 채널 현재 값과 다릅니다".into());
    }
    Ok(((**record).clone(), logical, native))
}

/// Asks the channel's running session to take `setting` and saves what it took while the transition
/// lock still orders commands, so a later command's value is never overwritten. `None`: its host
/// applies nothing in place, and nothing was saved.
async fn apply(
    shared: &Arc<SharedData>,
    (token, channel): (&str, ChannelId),
    setting: LiveSetting,
    save: impl FnOnce(LiveSetting, &mut crate::services::discord::DiscordBotSettings),
) -> Result<Option<SettingApplied>, String> {
    let asked_at = SystemTime::now();
    let transition = shared.session_transition_locks.lock(channel);
    let _transition = transition.lock().await;
    let reader = shared.clone();
    let timeout = command_wait();
    let applied = tokio::task::spawn_blocking(move || {
        let handle = tokio::runtime::Handle::current();
        let original = handle.block_on(target(&reader, channel))?;
        let (record, logical, native) = &original;
        let (host, session) = registry::execution_host(record).ok_or("pane endpoint 미확인")?;
        let request = SettingRequest {
            setting,
            logical_key: logical,
            provider_session: native,
            asked_at,
            current: &|| match handle.block_on(target(&reader, channel))? {
                now if now == original => Ok(()),
                _ => Err("pane 소유 실행 변경".into()),
            },
            timeout,
        };
        let session = HostSessionRef {
            kind: host.kind(),
            name: &session,
        };
        match host.apply_setting(session, &request) {
            Ok(applied) => Ok(Some(applied)),
            Err(HostError::Unsupported(..)) => Ok(None),
            Err(HostError::Protocol(why)) => Err(why),
            Err(error) => Err(format!("{error:?}")),
        }
    })
    .await
    .map_err(|e| e.to_string())??;
    if let Some(applied) = &applied {
        // No relaunch is queued: the running session already has this value.
        let mut settings = shared.settings.write().await;
        let mut candidate = settings.clone();
        save(applied.setting, &mut candidate);
        candidate
            .try_save_bot_settings(token)
            .map_err(|e| format!("pane에는 적용했지만 채널 설정 저장 실패: {e}"))?;
        *settings = candidate;
    }
    Ok(applied)
}

fn with_next_step(error: String) -> String {
    format!(
        "{error}. 채널의 Claude 화면에 뜬 안내를 확인하고 입력을 받을 수 있게 되면 같은 명령을 다시 실행해 주세요."
    )
}

/// `false`: the channel's host applies no effort to a running session.
pub(super) async fn effort(
    shared: &Arc<SharedData>,
    token: &str,
    channel: ChannelId,
    level: &'static str,
) -> Result<bool, String> {
    let key = channel.get().to_string();
    let setting = LiveSetting::Effort(level);
    let applied = apply(shared, (token, channel), setting, |_, settings| {
        settings
            .channel_effort_levels
            .insert(key, level.to_string());
    });
    let applied = applied.await.map_err(with_next_step)?;
    Ok(applied.is_some())
}

/// Applies on `channel`'s session and saves under `store`, the channel its fast setting is kept in;
/// answers the value now in effect and whether this changed it.
pub(in crate::services::discord::commands) async fn fast(
    shared: &Arc<SharedData>,
    token: &str,
    (channel, store): (ChannelId, ChannelId),
    desired: Option<bool>,
) -> Result<Option<(bool, bool)>, String> {
    let mirror = &shared.overrides.fast_mode_channels;
    let mut enabled = false;
    let setting = LiveSetting::Fast(desired);
    let applied = apply(shared, (token, channel), setting, |taken, settings| {
        enabled = taken == LiveSetting::Fast(Some(true));
        settings
            .channel_fast_modes
            .insert(store.get().to_string(), enabled);
        if enabled {
            mirror.insert(store);
        } else {
            mirror.remove(&store);
        }
    });
    let applied = applied.await.map_err(with_next_step)?;
    Ok(applied.map(|applied| (enabled, applied.changed)))
}
