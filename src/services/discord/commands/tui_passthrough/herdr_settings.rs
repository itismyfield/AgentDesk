//! Live settings changes on the channel's recorded pane, confirmed by its own fresh statusline.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use poise::serenity_prelude::ChannelId;
use serde_json::Value;

use super::super::config::{herdr_claude_tui, provider_settings::ProviderSettingsExt};
use super::SharedData;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedLookupKey, HostedRecord, HostedState, load_hosted_execution_pg,
};
use crate::services::claude_tui::{composer_lock, hook_bundle::statusline, host_input, input};
use crate::services::provider::ProviderKind;
use crate::services::session_host::{HerdrTarget, herdr_endpoints};
use crate::services::tmux_common as tc;

tokio::task_local! {
    pub(super) static COMMAND_WAIT: Duration;
}

pub(super) fn command_wait() -> Duration {
    COMMAND_WAIT
        .try_with(|&timeout| timeout)
        .unwrap_or(Duration::from_secs(45))
}

type Target = (HerdrTarget, String, String);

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
    herdr_claude_tui(&provider, channel, true)
        && match recorded(shared, &provider, channel).await {
            HostedLookup::Missing => true,
            HostedLookup::Found(row) => {
                matches!(&row.record, HostedRecord::Known(record) if record.state == HostedState::Retired)
            }
            _ => false,
        }
}

pub(super) async fn save_dormant_effort(
    shared: &Arc<SharedData>,
    token: &str,
    channel: ChannelId,
    level: &str,
) -> Option<std::io::Result<bool>> {
    let transition = shared.session_transition_locks.lock(channel);
    let _transition = transition.lock().await;
    if !dormant(shared, channel).await {
        return None;
    }
    let save = super::super::config::update_channel_effort;
    Some(save(shared, token, channel, &ProviderKind::Claude, level).await)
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
        || herdr_endpoints().working_dir(record).as_deref() != Some(std::path::Path::new(&cwd))
    {
        return Err("pane cwd·agent·session_id가 채널 현재 값과 다릅니다".into());
    }
    let pane = herdr_endpoints()
        .target(record)
        .ok_or("pane endpoint 미확인")?;
    Ok((pane, logical, native))
}

fn wait<T>(timeout: Duration, mut observe: impl FnMut() -> Result<T, String>) -> Result<T, String> {
    let deadline = Instant::now() + timeout;
    loop {
        let reason = match observe() {
            Ok(value) => return Ok(value),
            Err(reason) => reason,
        };
        if Instant::now() >= deadline {
            return Err(reason);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The pane's last 80 rows, or why Herdr's reply was refused.
fn screen(pane: &HerdrTarget) -> Result<String, String> {
    pane.capture_checked(-80)
        .map_err(|why| format!("pane 읽기 실패: {why:?}"))
}

/// Ok once the pane shows a ready composer under no dialog.
fn ready_pane(pane: &HerdrTarget) -> Result<(), String> {
    ready(&screen(pane)?)
        .then_some(())
        .ok_or("pane ready 대기 시간 초과".into())
}

fn ready(capture: &str) -> bool {
    !tc::tmux_capture_indicates_claude_tui_interactive_modal(capture)
        && input::final_prompt_ready(&input::prompt_readiness_snapshot_from_capture(
            Some(capture),
            true,
        ))
}

fn close_after(pane: &HerdrTarget, timeout: Duration, reason: String) -> String {
    let modal = tc::tmux_capture_indicates_claude_tui_interactive_modal;
    let closed = if screen(pane).map_or(true, |c| modal(&c)) {
        host_input::run_herdr(pane, &[input::TuiInputAction::Escape], None).into_legacy()
    } else {
        Ok(())
    };
    match closed.and_then(|()| wait(timeout, || ready_pane(pane))) {
        Ok(()) => reason,
        Err(why) => format!("{reason} (확인 창이 남았을 수 있음: {why})"),
    }
}

fn submit(
    pane: &HerdrTarget,
    timeout: Duration,
    command: String,
    applied: impl FnMut() -> Result<(), String>,
) -> Result<(), String> {
    use input::TuiInputAction::{Enter, Literal};
    host_input::run_herdr(pane, &[Literal(command), Enter], None)
        .into_legacy()
        .and_then(|()| wait(timeout, applied))
        .map_err(|reason| close_after(pane, timeout, reason))
}

fn with_next_step(error: String) -> String {
    format!(
        "{error}. 채널의 Claude 화면에 뜬 안내를 확인하고 입력을 받을 수 있게 되면 같은 명령을 다시 실행해 주세요."
    )
}

fn record(session: &str, after: f64) -> Result<Value, &'static str> {
    let path = statusline::record_path(&statusline::record_dir(), session);
    let bytes = std::fs::read(path).map_err(|_| "기록 없음")?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| "기록 형식 미확인")?;
    if value["session_id"].as_str() != Some(session) {
        return Err("다른 session_id 기록");
    }
    if !value["written_at"].as_f64().is_some_and(|at| at > after) {
        return Err("오래된 written_at 기록");
    }
    Ok(value)
}

/// Applies on a ready pane, then saves the applied value into the channel's settings while the
/// transition lock still orders commands, so a later command's value is never overwritten.
async fn with_ready_pane<T: Send + 'static>(
    shared: &Arc<SharedData>,
    (token, channel): (&str, ChannelId),
    apply: impl FnOnce(&HerdrTarget, &str, f64, Duration) -> Result<T, String> + Send + 'static,
    save: impl FnOnce(&T, &mut crate::services::discord::DiscordBotSettings),
) -> Result<T, String> {
    let after = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs_f64();
    let transition = shared.session_transition_locks.lock(channel);
    let _transition = transition.lock().await;
    let reader = shared.clone();
    let timeout = command_wait();
    let applied = tokio::task::spawn_blocking(move || -> Result<T, String> {
        let shared = reader;
        let handle = tokio::runtime::Handle::current();
        let original = handle.block_on(target(&shared, channel))?;
        let (pane, logical, native) = original.clone();
        wait(timeout, || ready_pane(&pane))?;
        composer_lock::with_composer_mutation_lock(&logical, || {
            if handle.block_on(target(&shared, channel))? != original {
                return Err("pane 소유 실행 변경".into());
            }
            let capture = screen(&pane)?;
            if !ready(&capture) {
                return Err("준비 상태가 바뀌었습니다".into());
            }
            let result = apply(&pane, &native, after, timeout)?;
            if handle.block_on(target(&shared, channel))? != original {
                return Err("적용 미확인: pane 소유 실행 변경".into());
            }
            Ok(result)
        })
    })
    .await
    .map_err(|e| e.to_string())??;
    // No relaunch is queued: the live pane already runs this value.
    let mut settings = shared.settings.write().await;
    let mut candidate = settings.clone();
    save(&applied, &mut candidate);
    candidate
        .try_save_bot_settings(token)
        .map_err(|e| format!("pane에는 적용했지만 채널 설정 저장 실패: {e}"))?;
    *settings = candidate;
    Ok(applied)
}

pub(super) async fn effort(
    shared: &Arc<SharedData>,
    token: &str,
    channel: ChannelId,
    level: &'static str,
) -> Result<(), String> {
    let apply = move |pane: &HerdrTarget, native: &str, after, timeout| {
        submit(pane, timeout, format!("/effort {level}"), || {
            let seen = &record(native, after).map_err(str::to_string)?["effort"]["level"];
            (seen.as_str() == Some(level))
                .then_some(())
                .ok_or_else(|| format!("effort.level 불일치: `{seen}`"))
        })
    };
    let key = channel.get().to_string();
    with_ready_pane(shared, (token, channel), apply, |(), settings| {
        settings
            .channel_effort_levels
            .insert(key, level.to_string());
    })
    .await
    .map_err(with_next_step)
}

/// Applies on `channel`'s pane and saves under `store`, the channel its fast setting is kept in.
pub(in crate::services::discord::commands) async fn fast(
    shared: &Arc<SharedData>,
    token: &str,
    (channel, store): (ChannelId, ChannelId),
    desired: Option<bool>,
) -> Result<(bool, bool), String> {
    if !herdr_claude_tui(&ProviderKind::Claude, channel, true) {
        return Err("Herdr /fast는 live Claude TUI pane에서만 지원합니다.".into());
    }
    let apply = move |pane: &HerdrTarget, native: &str, after, timeout| {
        let read = |after| {
            record(native, after).map_err(str::to_string)?["fast_mode"]
                .as_bool()
                .ok_or("fast_mode 없는 기록".into())
        };
        let before = wait(timeout, || read(after))?;
        let next = desired.unwrap_or(!before);
        if next == before {
            return Ok((next, false));
        }
        let sent_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_secs_f64();
        let command = format!("/fast {}", if next { "on" } else { "off" });
        submit(pane, timeout, command, || {
            let seen = read(sent_at)?;
            (seen == next)
                .then_some(())
                .ok_or_else(|| format!("fast_mode 불일치: `{seen}`"))
        })
        .map_err(|e| format!("적용 미확인: {e}"))?;
        Ok((next, true))
    };
    let mirror = &shared.overrides.fast_mode_channels;
    with_ready_pane(shared, (token, channel), apply, |&(next, _), settings| {
        settings
            .channel_fast_modes
            .insert(store.get().to_string(), next);
        if next {
            mirror.insert(store);
        } else {
            mirror.remove(&store);
        }
    })
    .await
    .map_err(with_next_step)
}
