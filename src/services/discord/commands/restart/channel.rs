#[cfg(unix)]
use std::sync::Arc;

use super::super::super::{Data, Error, SharedData};
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
#[cfg(unix)]
use crate::services::chat::actions::restart_hosted;
#[cfg(unix)]
use crate::services::chat::queue::input_owner::restart_gate::Gate;
use crate::services::session_host::host_decision::{HostDecision, host_decision};
#[cfg(unix)]
use crate::services::session_host::terminal_switch::Switch;

#[cfg(unix)]
const STOPS_ANSWER: &str = "진행 중인 답변은 여기서 멈춰요. 이미 나온 글은 남아요.";
#[cfg(unix)]
pub const TERMINAL_SWITCH_REFUSED: &str = "터미널 엔진을 바꾸지 않았어요.";

pub(super) async fn restart_refusal(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> Option<String> {
    let Ok(_transition) = shared
        .session_transition_locks
        .lock(channel_id)
        .try_lock_owned()
    else {
        return Some("세션 전환 중이에요.".into());
    };
    let refusal = super::super::super::admin_host_guard::managed_reset_refusal;
    refusal(shared, provider, channel_id, true, true, None).await
}

pub(super) async fn restart_channel<Say, SayFut>(
    data: &Data,
    channel_id: ChannelId,
    identity: (&str, &'static str, u64),
    say: Say,
) -> Result<(), Error>
where
    Say: Fn(String) -> SayFut,
    SayFut: std::future::Future<Output = Result<(), Error>>,
{
    let (user_name, command_name, operation_id) = identity;
    #[cfg(not(unix))]
    let _ = operation_id;
    log_command_received!(channel_id.get(), user_name, command_name);
    say("♻ 세션 다시 시작 중…".into()).await?;

    let (shared, provider) = (&data.shared, &data.provider);
    let pool = shared.pg_pool.as_ref();
    let token = Some(shared.token_hash.as_str());
    match host_decision(pool, token, Some(provider), channel_id.get()).await {
        HostDecision::Hold(reason) => {
            use super::super::channel_settings::notices::NO_HOST;
            return say(format!("♻ {NO_HOST} 다시 시작하지 않았어요. {reason}")).await;
        }
        #[cfg(unix)]
        HostDecision::Hosted { .. } => {
            return restart_hosted::run(
                shared.clone(),
                provider.clone(),
                channel_id,
                (&operation_id.to_string(), command_name, user_name),
                None,
                || say(STOPS_ANSWER.into()),
                &say,
            )
            .await;
        }
        #[cfg(not(unix))]
        HostDecision::Hosted { .. } => {}
        HostDecision::Unconfigured => {}
    }
    if let Some(reason) = restart_refusal(shared, provider, channel_id).await {
        return say(format!("♻ 세션을 다시 시작하지 않았어요. {reason}")).await;
    }
    Ok(())
}

#[cfg(unix)]
pub(in crate::services::chat::actions) async fn known_conversation(
    data: &Data,
    channel_id: ChannelId,
) -> Option<String> {
    let core = data.shared.core.lock().await;
    core.sessions
        .get(&channel_id)?
        .session_id
        .clone()
        .filter(|id| !id.trim().is_empty())
}

#[cfg(unix)]
pub(in crate::services::chat::actions) async fn keeps_old(data: &Data, channel: ChannelId) -> bool {
    use crate::services::chat::{agy_delivery::keeps_own_conversation, official_range};
    let known = restart_hosted::select(&data.shared, &data.provider, channel).await;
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
            let why = crate::services::chat::prompt::text_trim::command_reason(why);
            return say(format!("{TERMINAL_SWITCH_REFUSED} {why}")).await;
        }
    };
    if waiting.is_some() && !epoch.unchanged() {
        drop(switch);
        drop(waiting);
        return say("세션 초기화로 전환 요청을 취소했어요.".into()).await;
    }
    let by = (id, "/terminal", requester);
    let gate = waiting.map_or_else(|| Gate::begin(shared, channel_id, false), Ok);
    run_switch(data, channel_id, (switch, gate), by, say).await
}

#[cfg(unix)]
pub(in crate::services::chat::actions) async fn run_switch<Say, SayFut>(
    data: &Data,
    channel_id: ChannelId,
    switch: restart_hosted::GuardedSwitch,
    by: (&str, &'static str, &str),
    say: Say,
) -> Result<(), Error>
where
    Say: Fn(String) -> SayFut,
    SayFut: std::future::Future<Output = Result<(), Error>>,
{
    let outcome = switch.0.outcome.clone();
    restart_hosted::run(
        Arc::clone(&data.shared),
        data.provider.clone(),
        channel_id,
        by,
        Some(switch),
        || say(STOPS_ANSWER.into()),
        &say,
    )
    .await?;
    match outcome.response().await {
        Some(response) => say(response).await,
        None => Ok(()),
    }
}
