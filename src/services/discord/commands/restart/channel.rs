use crate::services::chat::outbound::channel::turn_io;
use std::sync::Arc;

use poise::serenity_prelude as serenity;

use super::super::super::{Data, Error, SharedData};
#[cfg(unix)]
use super::hosted;
use crate::domain::ids::ChannelId;
use crate::domain::provider::{ProviderInput, ProviderKind};
#[cfg(unix)]
use crate::services::chat::queue::input_owner::restart_gate::Gate;
use crate::services::chat::shared_state::ManagedReset;
use crate::services::chat::{
    mailbox_probe::channel_runs_turn, mailbox_stop::mailbox_cancel_active_turn,
};
use crate::services::session_host::host_decision::{HostDecision, host_decision};
#[cfg(unix)]
use crate::services::session_host::terminal_switch::Switch;

pub(super) const LOSES_TURN: &str = "⚠ 진행 중 턴 1회 손실 가능 — 안전하게 중단합니다.";
pub const GREETING_STARTED: &str = "인사말 전송이 시작됐습니다.";
#[cfg(unix)]
pub const TERMINAL_SWITCH_REFUSED: &str = "터미널 엔진을 바꾸지 않았어요.";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum RestartAction {
    NoActiveSession,
    ActiveSessionWithoutSessionId,
    ActiveSessionResumable { session_id: String },
}

pub(super) async fn resolve_restart_action(
    shared: &SharedData,
    channel_id: ChannelId,
) -> RestartAction {
    let snapshot = {
        let data = shared.core.lock().await;
        data.sessions
            .get(&channel_id)
            .map(|session| session.session_id.clone())
    };
    match snapshot {
        None => RestartAction::NoActiveSession,
        Some(Some(session_id)) if !session_id.trim().is_empty() => {
            RestartAction::ActiveSessionResumable { session_id }
        }
        Some(_) => RestartAction::ActiveSessionWithoutSessionId,
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum RestartSeedStatus {
    Started,
    Busy,
    Failed(String),
    RetryFailed(String),
}

pub(super) fn restart_resume_note(provider: &ProviderKind, action: &RestartAction) -> String {
    match action {
        RestartAction::ActiveSessionResumable { session_id } => {
            match provider.require(ProviderInput::Resume) {
                Ok(()) => format!(
                    "대화 컨텍스트는 session_id `{session_id}`에서 `--resume`으로 이어집니다."
                ),
                Err(reason) => format!("{reason} 신규 세션으로 시작합니다."),
            }
        }
        RestartAction::ActiveSessionWithoutSessionId => {
            "기존 session_id가 없어 신규 세션으로 시작합니다.".to_string()
        }
        RestartAction::NoActiveSession => {
            "활성 세션이 없어 가능한 경우 새 세션으로 시작합니다.".to_string()
        }
    }
}

pub(super) fn restart_seed_note(status: &RestartSeedStatus) -> String {
    match status {
        RestartSeedStatus::Started => GREETING_STARTED.to_string(),
        RestartSeedStatus::Busy => {
            "1회 재시도 후에도 처리 중이라 인사말 전송을 시작하지 못했습니다.".to_string()
        }
        RestartSeedStatus::Failed(error) => format!("인사말 전송 실패: {error}"),
        RestartSeedStatus::RetryFailed(error) => {
            format!("인사말 전송 1회 재시도 후 실패: {error}")
        }
    }
}

pub(super) fn build_restart_response(
    provider: &ProviderKind,
    action: &RestartAction,
    seed_status: &RestartSeedStatus,
) -> String {
    let header = format!("♻ 세션 재시작 요청 결과 (provider={}).", provider.as_str());
    let seed = restart_seed_note(seed_status);
    if *seed_status == RestartSeedStatus::Started {
        let resume = restart_resume_note(provider, action);
        format!("{header}\n{resume}\n{seed}")
    } else {
        format!("{header}\n{seed}")
    }
}

pub(super) async fn retry_restart_seed<Start, Fut>(mut start: Start) -> RestartSeedStatus
where
    Start: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<(), super::super::super::input::HeadlessTurnStartError>>,
{
    use super::super::super::input::HeadlessTurnStartError::{
        Conflict, Internal, InvalidTarget, SetupFailed,
    };
    const MAX_ATTEMPTS: usize = 2;
    const RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(1);

    for attempt in 0..MAX_ATTEMPTS {
        match start().await {
            Ok(_) => return RestartSeedStatus::Started,
            Err(Conflict(_) | SetupFailed(_)) if attempt + 1 < MAX_ATTEMPTS => {
                tokio::time::sleep(RETRY_DELAY).await;
            }
            Err(Conflict(_) | SetupFailed(_)) => {
                return RestartSeedStatus::Busy;
            }
            Err(cause @ (Internal(_) | InvalidTarget(_))) => {
                tracing::warn!(%cause, "restart seed failed");
                let error = if matches!(cause, InvalidTarget(_)) {
                    "대상 채널을 확인해 주세요."
                } else {
                    "내부 오류가 발생했어요. 잠시 후 다시 시도해 주세요."
                }
                .to_owned();
                return if attempt == 0 {
                    RestartSeedStatus::Failed(error)
                } else {
                    RestartSeedStatus::RetryFailed(error)
                };
            }
        }
    }

    RestartSeedStatus::Busy
}

pub(super) async fn restart_managed_session<Warn, WarnFut>(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    command_name: &'static str,
    warn_in_flight: Warn,
) -> Result<Result<(), String>, Error>
where
    Warn: FnOnce() -> WarnFut,
    WarnFut: std::future::Future<Output = Result<(), Error>>,
{
    let Ok(transition) = shared
        .session_transition_locks
        .lock(channel_id)
        .try_lock_owned()
    else {
        return Ok(Err("세션 전환 중이라 초기화하지 않았어요".into()));
    };
    let refusal = super::super::super::admin_host_guard::managed_reset_refusal;
    if let Some(reason) = refusal(shared, provider, channel_id, true, true, None).await {
        return Ok(Err(reason));
    }
    let cancelled = if channel_runs_turn(shared, channel_id).await {
        warn_in_flight().await?;
        let cancel = mailbox_cancel_active_turn(shared, channel_id).await;
        if let Some(token) = &cancel.token {
            super::super::super::stop::stop_active_turn(
                provider,
                token,
                crate::domain::tmux_cleanup::TmuxCleanupPolicy::PreserveSession,
                command_name,
            )
            .await;
        }
        cancel.token
    } else {
        None
    };

    let reset = super::super::control::reset_channel_provider_state(
        turn_io(http),
        shared,
        provider,
        channel_id,
        provider.require(ProviderInput::Resume).is_err(),
        Some((&transition, cancelled.as_ref())),
    )
    .await;
    Ok(match reset {
        ManagedReset::Applied(_) => Ok(()),
        ManagedReset::Refused(reason) | ManagedReset::SaveFailed(reason) => Err(reason),
    })
}

pub(super) async fn restart_channel<Say, SayFut, Seed, SeedFut>(
    http: &Arc<serenity::Http>,
    data: &Data,
    channel_id: ChannelId,
    identity: (&str, &'static str, u64),
    say: Say,
    start_seed: Seed,
) -> Result<(), Error>
where
    Say: Fn(String) -> SayFut,
    SayFut: std::future::Future<Output = Result<(), Error>>,
    Seed: FnOnce() -> SeedFut,
    SeedFut: std::future::Future<Output = RestartSeedStatus>,
{
    let (user_name, command_name, operation_id) = identity;
    #[cfg(not(unix))]
    let _ = operation_id;
    log_command_received!(channel_id.get(), user_name, command_name);
    say("♻ 세션 재시작 중...".into()).await?;

    let (shared, provider) = (&data.shared, &data.provider);
    let warn = || say(LOSES_TURN.into());
    let pool = shared.pg_pool.as_ref();
    let token = Some(shared.token_hash.as_str());
    match host_decision(pool, token, Some(provider), channel_id.get()).await {
        HostDecision::Hold(reason) => {
            return say(format!(
                "♻ 실행 호스트를 확인하지 못해 재시작하지 않았어요({reason})"
            ))
            .await;
        }
        #[cfg(unix)]
        HostDecision::Hosted { .. } => {
            return hosted::run(
                shared.clone(),
                provider.clone(),
                channel_id,
                (&operation_id.to_string(), command_name, user_name),
                None,
                warn,
                &say,
            )
            .await;
        }
        #[cfg(not(unix))]
        HostDecision::Hosted { .. } => {}
        HostDecision::Unconfigured => {}
    }
    let action = resolve_restart_action(shared, channel_id).await;
    let restarted = restart_managed_session(http, shared, provider, channel_id, command_name, warn);
    if let Err(reason) = restarted.await? {
        return say(format!("♻ 세션을 재시작하지 않았어요: {reason}")).await;
    }

    let seed_status = start_seed().await;
    say(build_restart_response(provider, &action, &seed_status)).await?;
    log_info_event!(
        "discord_restart_triggered",
        channel_id = channel_id.get(),
        user_name = %user_name,
        command = %command_name,
        provider = provider.as_str(),
        status = ?seed_status,
    );
    Ok(())
}

#[cfg(unix)]
pub(in crate::services::chat::actions) async fn known_conversation(
    data: &Data,
    channel_id: ChannelId,
) -> Option<String> {
    match resolve_restart_action(&data.shared, channel_id).await {
        RestartAction::ActiveSessionResumable { session_id } => Some(session_id),
        _ => None,
    }
}

#[cfg(unix)]
pub(in crate::services::chat::actions) async fn keeps_old(data: &Data, channel: ChannelId) -> bool {
    use crate::services::chat::{agy_delivery::keeps_own_conversation, official_range};
    let known = hosted::select(&data.shared, &data.provider, channel).await;
    let known = official_range::conversation(known, channel.get()).await;
    match (known, data.shared.pg_pool.as_ref()) {
        (Some(id), Some(pool)) => keeps_own_conversation(pool, &id).await,
        (id, _) => id.is_some(),
    }
}

#[cfg(unix)]
pub(super) async fn switch_terminal<Say, SayFut>(
    data: &Data,
    channel_id: ChannelId,
    engine: &str,
    (id, requester): (&str, &str),
    say: Say,
) -> Result<(), Error>
where
    Say: Fn(String) -> SayFut,
    SayFut: std::future::Future<Output = Result<(), Error>>,
{
    let shared = &data.shared;
    use crate::services::hosted_launch::clear_epoch::snapshot;
    let epoch = snapshot(data.provider.as_str(), &shared.token_hash, channel_id.get());
    let waiting = match shared.hold_opening_switch(channel_id, id, &epoch).await {
        Ok(waiting) => waiting,
        Err(why) => return say(format!("{TERMINAL_SWITCH_REFUSED} {why}")).await,
    };
    let conversation = known_conversation(data, channel_id).await;
    let of = (shared.pg_pool.as_ref(), &data.provider, channel_id.get());
    use crate::services::session_host::{surface_policy::current_mode, terminal_choice::Mode};
    let agy_screen = data.provider == ProviderKind::Antigravity
        && (crate::services::chat::status::e2e_cells::E2eCells::is_configured_cell(
            channel_id.get(),
        ) || {
            let old = keeps_old(data, channel_id).await;
            current_mode(&data.provider, channel_id.get(), old) == Ok(Mode::Tui)
        });
    let switch = match Switch::admit(of, engine, conversation, agy_screen).await {
        Ok(switch) => switch,
        Err(why) => {
            drop(waiting);
            let why = crate::services::chat::formatting::tool_markdown::command_reason(why);
            return say(format!("{TERMINAL_SWITCH_REFUSED} {why}")).await;
        }
    };
    if waiting.is_some() && !epoch.unchanged() {
        drop(switch);
        drop(waiting);
        return say("세션을 지워서 전환 요청을 취소했어요.".into()).await;
    }
    let by = (id, "/terminal", requester);
    let gate = waiting.map_or_else(|| Gate::begin(shared, channel_id, false), Ok);
    run_switch(data, channel_id, (switch, gate), by, LOSES_TURN, say).await
}

#[cfg(unix)]
pub(in crate::services::chat::actions) async fn run_switch<Say, SayFut>(
    data: &Data,
    channel_id: ChannelId,
    switch: hosted::GuardedSwitch,
    by: (&str, &'static str, &str),
    loses: &str,
    say: Say,
) -> Result<(), Error>
where
    Say: Fn(String) -> SayFut,
    SayFut: std::future::Future<Output = Result<(), Error>>,
{
    let outcome = switch.0.outcome.clone();
    hosted::run(
        Arc::clone(&data.shared),
        data.provider.clone(),
        channel_id,
        by,
        Some(switch),
        || say(loses.into()),
        &say,
    )
    .await?;
    match outcome.response().await {
        Some(response) => say(response).await,
        None => Ok(()),
    }
}
