#[cfg(unix)]
use crate::services::discord::commands::{effort_restart::resume_owed, hosted_seed_permit};
use crate::services::discord::{
    commands::reset_provider_session_if_pending, shared_state::RouterPorts,
};

pub(in crate::services::discord) const ROUTER_PORTS: RouterPorts = RouterPorts {
    #[cfg(unix)]
    agy_compact: |ctx, shared, token, channel, author| {
        Box::pin(async move {
            let reservation = super::HeadlessTurnReservation::agy_compact(shared, channel).await?;
            super::start_reserved_headless_turn_with_owner(
                ctx,
                channel,
                "/compact",
                author.0,
                author.1,
                shared,
                token,
                None,
                None,
                None,
                None,
                reservation,
            )
            .await
        })
    },
    #[cfg(unix)]
    open_conversation: |ctx, shared, token, channel, author| {
        Box::pin(super::start_reserved_headless_turn_with_owner(
            ctx,
            channel,
            "",
            author.0,
            author.1,
            shared,
            token,
            None,
            None,
            None,
            None,
            super::HeadlessTurnReservation::opening(),
        ))
    },
    owner_wake: super::message_handler::owner_wake,
    promote_readiness_blocked: |shared, provider, channel| {
        Box::pin(super::hosted_tui_promote_readiness_blocked(
            shared, provider, channel,
        ))
    },
    owned_original: super::input_payload::owned_original,
    #[cfg(unix)]
    attach_restarted_hosted_source: |pool, row, channel, reader| {
        use crate::services::discord::recovery_engine::hosted_attach::attach_restarted_hosted_source;
        Box::pin(attach_restarted_hosted_source(pool, row, channel, reader))
    },
    reset_pending: |io, shared, provider, channel, fast, start| {
        let reset = reset_provider_session_if_pending;
        Box::pin(reset(
            io.clone(),
            shared,
            provider,
            channel,
            fast,
            Some(start),
        ))
    },
    #[cfg(unix)]
    resume_owed: |shared, channel| Box::pin(resume_owed(shared, channel)),
    #[cfg(unix)]
    hosted_seed_permit: |shared, channel, context| {
        Box::pin(hosted_seed_permit(shared, channel, context))
    },
    #[cfg(unix)]
    owner_start_session_key: |shared, channel, context| {
        Box::pin(super::message_handler::owner_start_session_key(
            shared, channel, context,
        ))
    },
};
