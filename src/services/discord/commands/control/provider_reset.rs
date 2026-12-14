use super::*;
use crate::services::discord::session_transition::SessionTransitionLease;

pub(in crate::services::discord) async fn reset_channel_provider_state(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    reset_source: &str,
    reset_provider_state: bool,
    clear_history: bool,
    recreate_tmux: bool,
    start: Option<ResetStart<'_>>,
) -> ManagedReset {
    let Ok(_transition) = (match start {
        Some((guard, _)) => SessionTransitionLease::borrow(shared.as_ref(), channel_id, guard),
        None => SessionTransitionLease::try_acquire(shared.as_ref(), channel_id),
    }) else {
        return ManagedReset::Refused("세션 전환 중이라 초기화하지 않았어요".into());
    };
    if let Some(reason) = verified_codex_reset_refusal(shared, provider, channel_id).await {
        return ManagedReset::Refused(reason.to_owned());
    }
    let refusal = crate::services::discord::admin_host_guard::managed_reset_refusal;
    let (reset, recreate) = (reset_provider_state, recreate_tmux);
    if let Some(reason) = refusal(shared, provider, channel_id, reset, recreate, None).await {
        return ManagedReset::Refused(reason);
    }
    let expected = start.and_then(|(_, token)| token);
    let active = match shared.mailbox_peek(channel_id) {
        Some(mailbox) => mailbox.cancel_token().await,
        None => Ok(None),
    };
    if !active.is_ok_and(|token| token.as_ref().map(Arc::as_ptr) == expected.map(Arc::as_ptr)) {
        return ManagedReset::Refused("활성 턴 소유권이 확인되지 않아 세션을 유지했어요".into());
    }
    let tmux_name = {
        let mut data = shared.core.lock().await;
        data.sessions.get_mut(&channel_id).and_then(|session| {
            if reset_provider_state {
                session.clear_provider_session();
            }
            if clear_history {
                session.history.clear();
            }
            session
                .channel_name
                .as_ref()
                .map(|channel_name| provider.build_tmux_session_name(channel_name))
        })
    };

    if reset_provider_state {
        let key = resolve_session_key_for_clear(http, shared, channel_id, provider).await;
        let ended_nonce = tmux_name
            .as_deref()
            .filter(|_| provider.uses_managed_tmux_backend())
            .and_then(|name| {
                let load = crate::services::discord::inflight::load_inflight_state_read_only;
                let row = load(provider, channel_id.get());
                let ended = reset_managed_process_session(name);
                row.filter(|row| {
                    ended
                        && row.tmux_session_name.as_deref() == Some(name)
                        && row.hosted_execution_nonce.is_none()
                })
                .and_then(|row| row.turn_nonce)
            });
        let finish = crate::services::discord::adk_session::finish_provider_reset;
        if let Some(key) = key
            && let Err(error) = finish(shared, &key, ended_nonce.as_deref()).await
        {
            tracing::warn!(%error, "session reset write failed");
        }
    }

    if recreate_tmux && let Some(name) = tmux_name.as_deref() {
        crate::services::discord::commands::tmux_recreate::recreate_channel_tmux(
            shared,
            provider,
            channel_id,
            name,
            reset_source,
        )
        .await;
    }

    ManagedReset::Applied(tmux_name)
}
