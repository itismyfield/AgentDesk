use crate::services::chat::formatting::tool_markdown::command_reason;
use std::sync::Arc;
use std::time::Duration;

use crate::domain::ids::ChannelId;

use super::super::channel_settings::{
    Change, EFFORT_REFUSED, SettingOutcome::*, SettingResult, notices, unchanged,
};
use super::super::config::provider_settings::{inherited_launch_role, resume_channel_labels};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLookup, HostedRecord, HostedState,
};
use crate::domain::provider::ProviderKind;
use crate::services::chat::SharedData;
use crate::services::chat::previous_provider_session::canonical_lookup;
use crate::services::session_host::{
    HostPresence, LiveSetting, SettingApplied, SettingError, SettingRequest, hosted_run, registry,
};

tokio::task_local! {
    pub static COMMAND_WAIT: Duration;
}

pub fn command_wait() -> Duration {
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
        return HostedLookup::Unknown("세션 기록에 연결할 수 없어요".into());
    };
    canonical_lookup(pool, &shared.token_hash, provider, channel).await
}

pub async fn dormant(shared: &SharedData, channel: ChannelId) -> bool {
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

pub async fn started_ultra(shared: &SharedData, channel: ChannelId) -> bool {
    let HostedLookup::Found(row) = recorded(shared, &ProviderKind::Claude, channel).await else {
        return false;
    };
    matches!(row.record, HostedRecord::Known(record)
        if record.launch.as_ref().is_some_and(|launch| launch.starts_ultra()))
}

struct CachedSession {
    name: String,
    id: Option<String>,
    cwd: String,
    generation: u64,
}

fn recorded_name(lookup: HostedLookup) -> Result<String, String> {
    let HostedLookup::Found(row) = lookup else {
        return Err(notices::NO_SESSION.into());
    };
    let HostedRecord::Known(record) = row.record else {
        return Err(notices::NO_RECORD.into());
    };
    let parse = crate::domain::session_identity::naming::parse_provider_and_channel_from_tmux_name;
    let (_, name) = parse(&record.owner.logical_key).ok_or("세션에 연결된 채널을 찾지 못했어요")?;
    Ok(name)
}

pub async fn target_at(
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
    let snapshot = {
        let core = shared.core.lock().await;
        match core.sessions.get(&channel) {
            Some(s) if s.cleared => return Err(notices::SESSION_CLEARED.into()),
            Some(s) if s.session_id.is_some() || s.current_path.is_some() => Some(CachedSession {
                cwd: s
                    .current_path
                    .clone()
                    .ok_or("채널 작업 폴더를 찾지 못했어요")?,
                name: s
                    .channel_name
                    .clone()
                    .ok_or("세션에 연결된 채널을 찾지 못했어요")?,
                id: s.session_id.clone(),
                generation: s.selector_generation,
            }),
            _ => None,
        }
    };
    let cached = snapshot.as_ref();
    let target = verified_target(shared, provider, channel, endpoint, wait_for_id, cached).await;
    let Some(cached) = cached.filter(|s| !wait_for_id && s.id.is_none()) else {
        return target;
    };
    let target = target?;
    let id = target.2.as_ref().ok_or(notices::NO_NUMBER)?;
    let mut core = shared.core.lock().await;
    let session = core
        .sessions
        .get_mut(&channel)
        .ok_or(notices::SESSION_CHANGED)?;
    if session.cleared {
        return Err(notices::SESSION_CLEARED.into());
    }
    if session.selector_generation != cached.generation
        || session.current_path.as_ref() != Some(&cached.cwd)
        || session.channel_name.as_ref() != Some(&cached.name)
        || session.session_id.as_ref().is_some_and(|now| now != id)
    {
        return Err(notices::SESSION_CHANGED.into());
    }
    if session.session_id.is_none() {
        session.restore_provider_session(Some(id.clone()));
    }
    Ok(target)
}

async fn verified_target(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    endpoint: Option<(&str, &str)>,
    wait_for_id: bool,
    cached: Option<&CachedSession>,
) -> Result<Target, String> {
    let name = match cached {
        Some(s) => s.name.clone(),
        None => recorded_name(recorded(shared, provider, channel).await)?,
    };
    let logical = provider.build_tmux_session_name(&name);
    let pool = shared
        .pg_pool
        .as_ref()
        .ok_or("세션 기록에 연결할 수 없어요")?;
    let lookup = crate::services::chat::host_key_derivation::derive_hosted_lookup(
        pool,
        std::slice::from_ref(&shared.token_hash),
        provider,
        channel.get(),
        &logical,
    )
    .await;
    let HostedLookup::Found(found) = lookup else {
        return Err("채널에 연결된 세션을 읽지 못했어요".into());
    };
    let HostedRecord::Known(ref record) = found.record else {
        return Err(notices::NO_RECORD.into());
    };
    let owner = &record.owner;
    let pending = wait_for_id && record.state == HostedState::Pending && record.expected.is_some();
    if (!pending && record.state != HostedState::Bound)
        || owner.provider != provider.as_str()
        || owner.discord_token_hash != shared.token_hash
        || owner.channel_id != channel.get().to_string()
        || owner.logical_key != logical
    {
        return Err("현재 세션이 채널과 일치하지 않아요".into());
    }
    if let Some((key, node)) = endpoint
        && (owner.owner_node != node
            || record.location.as_ref().is_none_or(|location| {
                location.endpoint_config_key != key || location.execution_node != node
            }))
    {
        return Err("현재 세션의 실행 컴퓨터가 바뀌었어요".into());
    }
    let agent = crate::services::chat::settings::direct_role_binding(channel, Some(&name))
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
    .map_err(|e| format!("세션 정보를 읽지 못했어요. {}",command_reason(e)))?;
    let (cwd, recorded_agent, native) = metadata;
    let cwd = cwd.ok_or("채널 작업 폴더를 찾지 못했어요")?;
    if !wait_for_id && native.as_ref().is_none_or(|id| id.is_empty()) {
        return Err(notices::NO_NUMBER.into());
    }
    let cached_id = cached.and_then(|s| s.id.as_ref());
    if recorded_agent != agent
        || cached.is_some_and(|s| s.cwd != cwd)
        || cached_id.is_some() && cached_id != native.as_ref()
    {
        return Err("작업 폴더, 에이전트 또는 세션이 채널 설정과 달라요".into());
    }
    let pane = registry::execution_host(record).ok_or(notices::NO_HOST)?;
    if pending {
        if pane.presence() != Some(HostPresence::Present) {
            return Err("세션 실행 여부를 확인하지 못했어요".into());
        }
        return Ok(((**record).clone(), logical, cached_id.cloned()));
    }
    if pane.working_dir().as_deref() != Some(std::path::Path::new(&cwd)) {
        return Err("세션 작업 폴더가 채널 설정과 달라요".into());
    }
    Ok(((**record).clone(), logical, native))
}

pub struct Command {
    pub shared: Arc<SharedData>,
    pub channel: ChannelId,
    order: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl Drop for Command {
    fn drop(&mut self) {
        drop(self.order.take());
        #[cfg(unix)]
        self.shared.owner_wake(self.channel);
    }
}

impl Command {
    pub async fn begin(shared: &Arc<SharedData>, channel: ChannelId) -> Self {
        Self {
            shared: shared.clone(),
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
        save: impl FnOnce(LiveSetting, &mut crate::services::chat::DiscordBotSettings),
    ) -> Result<SettingApplied, SettingResult> {
        let (shared, channel) = (&self.shared, self.channel);
        let transition = shared.session_transition_locks.lock(channel);
        let reader = shared.clone();
        let timeout = command_wait();
        let result = tokio::task::spawn_blocking(move || {
            let handle = tokio::runtime::Handle::current();
            let target =
                || handle.block_on(target_at(&reader, &ProviderKind::Claude, channel, None));
            let original = target()?;
            let (record, logical, native) = &original;
            let run = hosted_run::of(record).ok_or_else(|| notices::NO_HOST.to_owned())?;
            let request = SettingRequest {
                setting,
                channel_model: model.as_deref(),
                logical_key: logical,
                provider_session: native
                    .as_deref()
                    .ok_or_else(|| notices::NO_NUMBER.to_owned())?,
                current: &|| match target()? {
                    now if now == original => Ok(()),
                    _ => Err(notices::SESSION_CHANGED.into()),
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
        .unwrap_or_else(|e| Err(SettingError::Unconfirmed(e.to_string())));
        let (applied, _transition) = result.map_err(|e| with_next_step(setting, e))?;
        if applied.relaunch.is_some() {
            return Ok(applied);
        }
        let mut settings = shared.settings.write().await;
        let mut candidate = settings.clone();
        save(applied.setting, &mut candidate);
        candidate.try_save_bot_settings(token).map_err(|e| {
            let why = command_reason(e);
            (Failed, format!("지금 세션에 적용했지만 채널 설정을 저장하지 못했어요. 다음 실행에는 반영되지 않아요. {why}"))
        })?;
        *settings = candidate;
        Ok(applied)
    }

    pub async fn effort(&self, token: &str, level: &'static str) -> SettingResult {
        let key = self.channel.get().to_string();
        let setting = LiveSetting::Effort(level);
        let mut saved_changed = false;
        let applied = self.apply(token, (setting, None), |_, settings| {
            saved_changed = settings
                .channel_effort_levels
                .insert(key, level.to_string())
                .as_deref()
                != Some(level);
        });
        let change = Change::Effort(level);
        match applied.await {
            Err(result) => result,
            Ok(applied) if applied.changed => (Applied, change.applied() + &applied.note),
            Ok(_) if saved_changed => (Applied, change.saved()),
            Ok(_) => (Unchanged, unchanged(level)),
        }
    }

    pub async fn fast(
        &self,
        token: &str,
        store: ChannelId,
        desired: Option<bool>,
        model: Option<String>,
    ) -> Result<(bool, SettingApplied), String> {
        let mut enabled = false;
        let setting = LiveSetting::Fast(desired);
        let applied = self.apply(token, (setting, model), |taken, settings| {
            enabled = taken == LiveSetting::Fast(Some(true));
            settings
                .channel_fast_modes
                .insert(store.get().to_string(), enabled);
        });
        let applied = applied.await.map_err(|(_, reason)| reason)?;
        Ok((enabled, applied))
    }
}

fn with_next_step(setting: LiveSetting, error: SettingError) -> SettingResult {
    let (outcome, told) = match (setting, &error) {
        (LiveSetting::Effort(_), SettingError::NotSent(_)) => (Refused, EFFORT_REFUSED),
        (LiveSetting::Fast(_), SettingError::NotSent(_)) => {
            (Refused, "빠른 모드를 바꾸지 않았어요.")
        }
        (LiveSetting::Effort(_), _) => (Failed, "추론 강도 적용 여부를 확인하지 못했어요."),
        (LiveSetting::Fast(_), _) => (Failed, "빠른 모드 적용 여부를 확인하지 못했어요."),
    };
    let reason = command_reason(error);
    let reason = reason.trim_end_matches('.');
    (
        outcome,
        format!(
            "{told} {reason}. 채널의 Claude 화면을 보고 입력 가능할 때 같은 명령을 다시 실행해 주세요."
        ),
    )
}
