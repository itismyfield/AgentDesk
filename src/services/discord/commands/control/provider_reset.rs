use super::*;

pub(in crate::services::discord) async fn reset_channel_provider_state(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    reset_provider_state: bool,
    start: Option<ResetStart<'_>>,
) -> ManagedReset {
    let Some(_transition) = provider_reset_transition(shared, channel_id, start) else {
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
    if reset_provider_state {
        let Some(key) = resolve_session_key_for_clear(http, shared, channel_id, provider).await
        else {
            return ManagedReset::Refused("세션 기록을 특정하지 못했어요".into());
        };
        let finish = crate::services::discord::adk_session::finish_provider_reset;
        match finish(shared.pg_pool.as_ref(), &key, false).await {
            Ok(previous) => shared.archive_replaced_session(
                provider,
                channel_id,
                (previous.as_deref(), None),
                Some(http),
            ),
            Err(error) => {
                tracing::warn!(%error, "session reset write failed");
                return ManagedReset::Refused("세션 기록 초기화를 확인하지 못했어요".into());
            }
        }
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
    ManagedReset::Applied(tmux_name)
}

fn unverified_reset() -> ManagedReset {
    ManagedReset::Refused("활성 턴 소유권이 확인되지 않아 세션을 유지했어요".into())
}
