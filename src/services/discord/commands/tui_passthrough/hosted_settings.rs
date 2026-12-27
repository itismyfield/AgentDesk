use std::sync::Arc;
use std::time::Duration;

use poise::serenity_prelude::ChannelId;

use super::super::config::provider_settings::{
    ProviderSettingsExt, inherited_launch_role, resume_channel_labels,
};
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
    HostPresence, LiveSetting, SettingApplied, SettingError, SettingRequest, hosted_run, registry,
};

tokio::task_local! {
    pub(super) static COMMAND_WAIT: Duration;
}

pub(super) fn command_wait() -> Duration {
    COMMAND_WAIT
        .try_with(|&timeout| timeout)
        .unwrap_or(Duration::from_secs(45))
}

type Target = (HostedExecution, String, Option<String>);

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

pub(super) async fn started_ultra(shared: &SharedData, channel: ChannelId) -> bool {
    let HostedLookup::Found(row) = recorded(shared, &ProviderKind::Claude, channel).await else {
        return false;
    };
    matches!(row.record, HostedRecord::Known(record)
        if record.launch.as_ref().is_some_and(|launch| launch.starts_ultra()))
}

async fn identity(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    wait_for_id: bool,
) -> Result<(Option<String>, Option<String>, String), String> {
    {
        let core = shared.core.lock().await;
        if let Some(session) = core.sessions.get(&channel) {
            if wait_for_id && session.cleared {
                return Err("초기화된 세션입니다".into());
            }
            let id = &session.session_id;
            if id.is_some() || session.current_path.is_some() {
                if !wait_for_id && id.is_none() {
                    return Err("pane session_id 없음".into());
                }
                let cwd = session.current_path.as_ref().ok_or("채널 cwd 없음")?;
                let name = session
                    .channel_name
                    .as_ref()
                    .ok_or("pane logical key 없음")?;
                return Ok((id.clone(), Some(cwd.clone()), name.clone()));
            }
        }
    }
    let HostedLookup::Found(row) = recorded(shared, provider, channel).await else {
        return Err("live pane 세션 없음".into());
    };
    let HostedRecord::Known(record) = row.record else {
        return Err("pane 실행 기록 미확인".into());
    };
    let parse = crate::services::provider::parse_provider_and_channel_from_tmux_name;
    let (_, name) = parse(&record.owner.logical_key).ok_or("pane logical key 없음")?;
    Ok((None, None, name))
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
    let wait_for_id = endpoint.is_some() && *provider == ProviderKind::Claude;
    let (cached_id, cached_cwd, name) = identity(shared, provider, channel, wait_for_id).await?;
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
    let pending = wait_for_id && record.state == HostedState::Pending && record.expected.is_some();
    if (!pending && record.state != HostedState::Bound)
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
    let agent = crate::services::discord::settings::direct_role_binding(channel, Some(&name))
        .map(|b| b.role_id);
    let agent = match agent {
        Some(agent) => Some(agent),
        None => {
            let labels = resume_channel_labels(shared, channel).await;
            let (_, parent, _) = labels.unwrap_or_default();
            inherited_launch_role(channel, Some(&name), parent).map(|b| b.role_id)
        }
    };
    let agent = agent.or(shared.settings.read().await.agent.clone());
    let metadata: (Option<String>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT cwd, agent_id, claude_session_id FROM sessions WHERE id = $1 AND hosted_execution = $2 AND provider = $3",
    )
    .bind(found.session_id())
    .bind(serde_json::to_value(record).map_err(|e| e.to_string())?)
    .bind(provider.as_str())
    .fetch_one(pool)
    .await
    .map_err(|e| format!("pane 실행 메타데이터: {e}"))?;
    let (cwd, recorded_agent, native) = metadata;
    let cwd = cwd.ok_or("채널 cwd 없음")?;
    if !wait_for_id && native.is_none() {
        return Err("pane session_id 없음".into());
    }
    if recorded_agent != agent
        || cached_cwd.is_some_and(|path| path != cwd)
        || cached_id.is_some() && cached_id != native
    {
        return Err("pane cwd·agent·session_id가 채널 현재 값과 다릅니다".into());
    }
    let pane = registry::recorded(record).ok_or("pane endpoint 미확인")?;
    if pending {
        if pane.presence() != Some(HostPresence::Present) {
            return Err("실행 중인 pane 미확인".into());
        }
        return Ok(((**record).clone(), logical, cached_id));
    }
    if pane.working_dir().as_deref() != Some(std::path::Path::new(&cwd)) {
        return Err("pane cwd가 채널 현재 값과 다릅니다".into());
    }
    Ok(((**record).clone(), logical, native))
}

pub(in crate::services::discord::commands) struct Command<'a> {
    shared: &'a Arc<SharedData>,
    channel: ChannelId,
    order: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl Drop for Command<'_> {
    fn drop(&mut self) {
        drop(self.order.take());
        #[cfg(unix)]
        (self.shared.router_ports.owner_wake)(self.shared, self.channel);
    }
}

impl<'a> Command<'a> {
    pub(in crate::services::discord::commands) async fn begin(
        shared: &'a Arc<SharedData>,
        channel: ChannelId,
    ) -> Self {
        Self {
            shared,
            channel,
            order: Some(
                shared
                    .restart
                    .setting_commands
                    .lock(channel)
                    .lock_owned()
                    .await,
            ),
        }
    }

    async fn apply(
        &self,
        token: &str,
        (setting, model): (LiveSetting, Option<String>),
        store: ChannelId,
        save: impl FnOnce(LiveSetting, &mut crate::services::discord::DiscordBotSettings),
    ) -> Result<SettingApplied, SettingError> {
        let (shared, channel) = (self.shared, self.channel);
        let transition = shared.session_transition_locks.lock(channel);
        let reader = shared.clone();
        let timeout = command_wait();
        let (applied, _transition) = tokio::task::spawn_blocking(move || {
            let handle = tokio::runtime::Handle::current();
            let target =
                || handle.block_on(target_at(&reader, &ProviderKind::Claude, channel, None));
            let original = target()?;
            let (record, logical, native) = &original;
            let run = hosted_run::of(record).ok_or_else(|| "pane endpoint 미확인".to_owned())?;
            let request = SettingRequest {
                setting,
                channel_model: model.as_deref(),
                logical_key: logical,
                provider_session: native
                    .as_deref()
                    .ok_or_else(|| "pane session_id 없음".to_owned())?,
                current: &|| match target()? {
                    now if now == original => Ok(()),
                    _ => Err("pane 소유 실행 변경".into()),
                },
                timeout,
            };
            let applied = hosted_run::apply_setting(&*run, &request, || {
                let held = transition.clone().try_lock_owned().ok()?;
                let idle = reader
                    .mailbox_peek(channel)
                    .is_none_or(|mailbox| handle.block_on(mailbox.has_active_turn()) == Ok(false));
                idle.then_some(held)
            })?;
            let held = transition.blocking_lock_owned();
            (request.current)().map_err(SettingError::Unconfirmed)?;
            Ok::<_, SettingError>((applied, held))
        })
        .await
        .map_err(|e| SettingError::Unconfirmed(e.to_string()))??;
        if applied.relaunch.is_some() {
            return Ok(applied);
        }
        let _store_transition = if store != channel {
            Some(
                shared
                    .session_transition_locks
                    .lock(store)
                    .try_lock_owned()
                    .map_err(|_| {
                        SettingError::Unconfirmed(
                            "부모 채널 전환 중이라 설정 저장을 확인하지 못했어요".into(),
                        )
                    })?,
            )
        } else {
            None
        };
        let mut settings = shared.settings.write().await;
        let mut candidate = settings.clone();
        save(applied.setting, &mut candidate);
        candidate
            .try_save_bot_settings(token)
            .map_err(|e| format!("pane에는 적용했지만 채널 설정 저장 실패: {e}"))
            .map_err(SettingError::Unconfirmed)?;
        *settings = candidate;
        Ok(applied)
    }

    pub(super) async fn effort(
        &self,
        token: &str,
        level: &'static str,
    ) -> Result<String, SettingError> {
        let key = self.channel.get().to_string();
        let setting = LiveSetting::Effort(level);
        let applied = self.apply(token, (setting, None), self.channel, |_, settings| {
            settings
                .channel_effort_levels
                .insert(key, level.to_string());
        });
        Ok(applied.await?.note)
    }

    pub(in crate::services::discord::commands) async fn fast(
        &self,
        token: &str,
        store: ChannelId,
        desired: Option<bool>,
        model: Option<String>,
    ) -> Result<(bool, SettingApplied), String> {
        let mut enabled = false;
        let setting = LiveSetting::Fast(desired);
        let applied = self.apply(token, (setting, model), store, |taken, settings| {
            enabled = taken == LiveSetting::Fast(Some(true));
            settings
                .channel_fast_modes
                .insert(store.get().to_string(), enabled);
        });
        let unconfirmed = |e| format!("적용 미확인: {}", with_next_step(e));
        let applied = applied.await.map_err(unconfirmed)?;
        Ok((enabled, applied))
    }
}

pub(super) fn with_next_step(error: SettingError) -> String {
    format!(
        "{error}. 채널의 Claude 화면에 뜬 안내를 확인하고 입력을 받을 수 있게 되면 같은 명령을 다시 실행해 주세요."
    )
}
