#[cfg(unix)]
use super::super::config::provider_settings::feature_settings_parent;
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::discord::shared_state::TurnIo;
use crate::services::discord::{
    DiscordBotSettings, SharedData, adk_session, admin_host_guard::host_decision_of,
    session_runtime, session_transition::SessionTransitionLease, settings::save_bot_settings,
    shared_state::ManagedReset,
};
use crate::services::session_host::surface_policy::uses_relay;
use crate::services::turn_orchestrator::ResetStart;
use std::sync::Arc;

const SETTINGS_CHANGE: &str = "세션 설정 변경";

pub async fn resolve_session_key_for_clear(
    io: &TurnIo,
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    provider: &ProviderKind,
) -> Option<String> {
    if let Some(key) = adk_session::build_adk_session_key(shared, channel_id, provider, None).await
    {
        return Some(key);
    }

    for attempt in 0..2 {
        if let Some(channel_name) = session_runtime::fallback_channel_name(io, channel_id).await {
            return Some(build_fallback_session_key_for_clear(
                &shared.token_hash,
                provider,
                &channel_name,
            ));
        }
        if attempt == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }
    None
}

pub fn build_fallback_session_key_for_clear(
    token_hash: &str,
    provider: &ProviderKind,
    channel_name: &str,
) -> String {
    let tmux_name = provider.build_tmux_session_name(channel_name);
    adk_session::build_namespaced_session_key(token_hash, provider, &tmux_name)
}

pub async fn reset_provider_session_if_pending(
    io: TurnIo,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    fast_mode_channel_id: ChannelId,
    start: Option<ResetStart<'_>>,
) -> Option<ManagedReset> {
    if let Some(pool) = &shared.pg_pool {
        let reset = crate::db::agents::channel_snapshot(pool, channel_id.get()).await;
        let Ok(state) = reset else {
            return Some(unverified_reset());
        };
        if state["reset"][provider.as_str()] == true {
            if crate::services::discord::agy_delivery::autonomous::has_running(
                channel_id.get(),
                provider.as_str(),
            ) || crate::db::agents::background(pool, channel_id.get(), provider.as_str())
                .await
                .unwrap_or(true)
            {
                return Some(unverified_reset());
            }
            let result =
                reset_channel_provider_state(io, shared, provider, channel_id, true, start).await;
            if !matches!(result, ManagedReset::Refused(_))
                && crate::db::agents::update_channel(pool, channel_id.get(), |s| {
                    s["reset"][provider.as_str()] = false.into()
                })
                .await
                .is_err()
            {
                return Some(unverified_reset());
            }
            return Some(result);
        }
    }
    let (fast, relaunch) = {
        let settings = shared.settings.read().await;
        (
            settings.fast_reset_pending(fast_mode_channel_id, Some(provider)),
            *provider == ProviderKind::Claude
                && settings
                    .channel_relaunch_pending
                    .contains(&channel_id.to_string()),
        )
    };
    let pending_models = &shared.overrides.model_session_reset_pending;
    let model = pending_models.contains(&channel_id);
    if !fast && !model && !relaunch {
        return None;
    }
    if host_decision_of(shared, provider, channel_id.get())
        .await
        .endpoint()
        .is_some()
    {
        let applied_now =
            *provider != ProviderKind::Antigravity && uses_relay(provider, channel_id.get());
        if defer_session_settings(shared, provider, channel_id, fast_mode_channel_id).await
            && !applied_now
            && let Err(error) = shared
                .say(
                    channel_id,
                    "현재 대화는 유지됩니다. 저장한 설정은 다음 세션을 시작할 때 적용됩니다.",
                    false,
                )
                .await
        {
            tracing::warn!(channel_id = channel_id.get(), %error, "settings notice failed");
        }
        return None;
    }
    let reset =
        reset_channel_provider_state(io.clone(), shared, provider, channel_id, true, start).await;
    if let ManagedReset::Refused(reason) = &reset {
        let notice = format!("{SETTINGS_CHANGE}을(를) 적용하지 않았어요: {reason}");
        if let Err(error) = (io.notify)(channel_id, notice).await {
            tracing::warn!(channel_id = channel_id.get(), %error, "refusal notice failed");
        }
        return Some(reset);
    }
    if model {
        pending_models.remove(&channel_id);
    }
    if fast || relaunch {
        let mut settings = shared.settings.write().await;
        consume_saved_settings(
            shared,
            &mut settings,
            fast.then_some(fast_mode_channel_id),
            Some(provider),
            relaunch.then_some(channel_id),
        );
    }
    Some(reset)
}

async fn defer_session_settings(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    feature_channel_id: ChannelId,
) -> bool {
    let mut settings = shared.settings.write().await;
    let model = shared
        .overrides
        .model_session_reset_pending
        .remove(&channel_id)
        .is_some();
    let relaunch = (*provider == ProviderKind::Claude).then_some(channel_id);
    consume_saved_settings(
        shared,
        &mut settings,
        Some(feature_channel_id),
        Some(provider),
        relaunch,
    ) || model
}

pub fn consume_saved_settings(
    shared: &SharedData,
    settings: &mut DiscordBotSettings,
    fast_channel: Option<ChannelId>,
    provider: Option<&ProviderKind>,
    relaunch_channel: Option<ChannelId>,
) -> bool {
    let fast = fast_channel.is_some_and(|id| settings.clear_fast_reset(id, provider));
    let relaunch = relaunch_channel
        .is_some_and(|id| settings.channel_relaunch_pending.remove(&id.to_string()));
    if (fast || relaunch)
        && let Some(token) = shared.http.cached_bot_token.get()
    {
        save_bot_settings(token, settings);
    }
    fast || relaunch
}

#[cfg(unix)]
pub async fn consume_reflected(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
) {
    let mut settings = shared.settings.write().await;
    let own = settings
        .channel_fast_modes
        .contains_key(&channel_id.to_string());
    let fast_channel = feature_settings_parent(channel_id)
        .filter(|_| !own)
        .unwrap_or(channel_id);
    shared
        .overrides
        .model_session_reset_pending
        .remove(&channel_id);
    consume_saved_settings(
        shared,
        &mut settings,
        Some(fast_channel),
        Some(provider),
        Some(channel_id),
    );
}

pub async fn reset_channel_provider_state(
    io: TurnIo,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    reset_provider_state: bool,
    start: Option<ResetStart<'_>>,
) -> ManagedReset {
    let transition = match start {
        Some((guard, _)) => SessionTransitionLease::borrow(shared.as_ref(), channel_id, guard),
        None => SessionTransitionLease::try_acquire(shared.as_ref(), channel_id),
    };
    let Ok(_transition) = transition else {
        return ManagedReset::Refused("세션 전환 중이라 초기화하지 않았어요".into());
    };
    let refusal = crate::services::discord::admin_host_guard::managed_reset_refusal;
    if let Some(reason) = refusal(
        shared,
        provider,
        channel_id,
        reset_provider_state,
        false,
        None,
    )
    .await
    {
        return ManagedReset::Refused(reason);
    }
    let expected = start.and_then(|(_, token)| token);
    let active = match shared.mailbox_peek(channel_id) {
        Some(mailbox) => mailbox.cancel_token().await,
        None => Ok(None),
    };
    let Ok(active) = active else {
        return unverified_reset();
    };
    if active
        .as_ref()
        .is_some_and(|token| !expected.is_some_and(|expected| Arc::ptr_eq(token, expected)))
    {
        return unverified_reset();
    }
    if reset_provider_state
        && active.as_ref().is_some_and(|token| {
            token.tmux_session_name().is_some()
                || token.hosted_interrupt_state().is_some()
                || token.captured_child_process().is_some_and(|process| {
                    !process.identity.is_some_and(|identity| {
                        identity.probe(process.pid)
                            == crate::services::process::ProcessIdentityProbe::GoneOrReused
                    })
                })
        })
    {
        return unverified_reset();
    }
    let tmux_name = {
        let mut data = shared.core.lock().await;
        data.sessions.get_mut(&channel_id).and_then(|session| {
            if reset_provider_state {
                session.clear_provider_session();
            }
            session
                .channel_name
                .as_ref()
                .map(|channel_name| provider.build_tmux_session_name(channel_name))
        })
    };

    if reset_provider_state {
        let key = resolve_session_key_for_clear(&io, shared, channel_id, provider).await;
        let finish = crate::services::discord::adk_session::finish_provider_reset;
        if let Some(key) = key {
            match finish(shared.pg_pool.as_ref(), shared.api_port, &key, false).await {
                Ok(previous) => (io.archive)(shared, provider, channel_id, previous.as_deref()),
                Err(error) => tracing::warn!(%error, "session reset write failed"),
            }
        }
    }

    ManagedReset::Applied(tmux_name)
}

fn unverified_reset() -> ManagedReset {
    ManagedReset::Refused("활성 턴 소유권이 확인되지 않아 세션을 유지했어요".into())
}
