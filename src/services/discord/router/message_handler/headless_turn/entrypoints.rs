use super::*;

#[allow(clippy::too_many_arguments)]
pub(in crate::services::discord) async fn start_reserved_headless_turn_with_owner(
    ctx: &serenity::Context,
    channel_id: ChannelId,
    prompt: &str,
    request_owner_name: &str,
    request_owner: UserId,
    shared: &Arc<SharedData>,
    token: &str,
    source: Option<&str>,
    metadata: Option<serde_json::Value>,
    channel_name_hint: Option<String>,
    is_dm_hint: Option<bool>,
    reservation: HeadlessTurnReservation,
) -> Result<HeadlessTurnStartOutcome, HeadlessTurnStartError> {
    Box::pin(start_reserved_headless_turn_admitted(
        ctx,
        channel_id,
        prompt,
        request_owner_name,
        request_owner,
        shared,
        token,
        source,
        metadata,
        channel_name_hint,
        is_dm_hint,
        reservation,
        None,
        false,
    ))
    .await
}

/// An owner front kept with a start's provenance starts as its legacy start would, under the
/// owner's claim, so session key, role, workspace and fresh boundary resolve the same way.
pub(in crate::services::discord) async fn start_owner_headless(
    (ctx, shared, token): (&serenity::Context, &Arc<SharedData>, &str),
    channel: ChannelId,
    (prompt, context): (&str, &serde_json::Value),
    owner: super::super::OwnerTurn,
) -> Result<HeadlessTurnStartOutcome, HeadlessTurnStartError> {
    if retired_dm_target(context) {
        return Err(HeadlessTurnStartError::InvalidTarget(
            "DM turn targets are retired".into(),
        ));
    }
    let text = |key: &str| context[key].as_str().map(str::to_owned);
    let source = text("source");
    let name = text("request_owner_name").or(source.clone());
    let request_owner = UserId::new(context["request_owner"].as_u64().unwrap_or(1));
    let metadata = Some(context["metadata"].clone()).filter(|m| !m.is_null());
    let reservation = super::super::super::turn_start::owner_headless_turn(MessageId::new(
        owner.front().1.message_id,
    ));
    Box::pin(start_reserved_headless_turn_admitted(
        ctx,
        channel,
        prompt,
        name.as_deref().unwrap_or("system"),
        request_owner,
        shared,
        token,
        source.as_deref(),
        metadata,
        text("channel_name_hint"),
        context["is_dm"].as_bool(),
        reservation,
        Some(owner),
        false,
    ))
    .await
}

pub(super) async fn verify_thread_worker(
    shared: &SharedData,
    child: ChannelId,
    parent: Option<&(ChannelId, Option<String>)>,
    role: &ResolvedThreadRoleBinding,
    metadata: Option<&serde_json::Value>,
) -> Result<(), HeadlessTurnStartError> {
    use crate::services::agents::{delegation::thread_worker, input_result::metadata_origin_id};
    let refused = || HeadlessTurnStartError::InvalidTarget("thread_worker_scope_unverified".into());
    let pool = shared.pg_pool.as_ref().ok_or_else(refused)?;
    let (parent, _) = parent.ok_or_else(refused)?;
    let allowed_parent = crate::config::snapshot().and_then(|config| {
        let agent = role.role_binding.as_ref()?.role_id.as_str();
        thread_worker::parent_provider(&config, *parent, agent)
    });
    if !role.inherits_from(*parent) || allowed_parent.as_ref() != Some(&shared.provider) {
        return Err(refused());
    }
    let metadata = metadata.ok_or_else(refused)?;
    let origin = metadata_origin_id(Some(metadata)).ok_or_else(refused)?;
    let scope = thread_worker::scope(pool, &origin)
        .await
        .map_err(|_| HeadlessTurnStartError::Internal("delegation_route_unavailable".into()))?
        .ok_or_else(refused)?;
    scope
        .verifies(
            (parent.get(), child.get()),
            &shared.provider,
            role.role_binding
                .as_ref()
                .map(|binding| binding.role_id.as_str()),
            metadata,
        )
        .then_some(())
        .ok_or_else(refused)
}

pub(super) async fn headless_session_key(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    provider: &ProviderKind,
) -> Option<String> {
    build_adk_session_key(shared, channel, provider, None).await
}

/// The session key a kept start's headless turn runs under, built as that turn builds it.
#[cfg(unix)]
pub(in crate::services::discord) async fn owner_start_session_key(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    _: &serde_json::Value,
) -> Option<String> {
    headless_session_key(shared, channel, &shared.provider).await
}

/// A kept start's channel key, and whether its verified thread determines the physical pane.
#[cfg(unix)]
pub(in crate::services::discord) async fn owner_channel_start_key(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    _: &serde_json::Value,
) -> Option<(Option<String>, bool)> {
    let key =
        crate::services::discord::adk_session::turn_session_key(shared, channel, &shared.provider)
            .await;
    Some((key, false))
}

/// A start whose pane its channel's name gives, while the lookup of that name failed.
#[derive(Debug)]
pub(in crate::services::discord) struct Unnamed;

pub(in crate::services::discord) async fn owner_start_pane(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    context: &serde_json::Value,
) -> Result<Option<(String, bool)>, Unnamed> {
    let hint = context["channel_name_hint"].as_str().map(str::to_owned);
    let channel_name = start_channel_name(shared, channel, hint).await;
    let named = channel_name.as_ref().ok().and_then(Option::as_deref);
    let provider = &shared.provider;
    let mut pane = headless_tmux_session_name(provider, named);
    if pane.is_none() {
        let takes_pane = provider.uses_managed_tmux_backend();
        return match channel_name {
            Err(unnamed) if takes_pane => Err(unnamed),
            _ => Ok(None),
        };
    }
    let key = headless_session_key(shared, channel, provider).await;
    crate::services::discord::session_locator::headless_registration(
        &mut pane,
        key.as_deref(),
        true,
    );
    Ok(pane.map(|pane| (pane, true)))
}

/// The channel name a headless start names its pane by: the session's, else its hint, else the
/// name Discord gives the channel, else its registered fallback; `Err` when Discord's lookup
/// failed and no fallback names it.
async fn start_channel_name(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    hint: Option<String>,
) -> Result<Option<String>, Unnamed> {
    let named = {
        let data = shared.core.lock().await;
        let session = data.sessions.get(&channel);
        session.and_then(|session| session.channel_name.clone())
    };
    if let Some(name) = named.or(hint) {
        return Ok(Some(name));
    }
    // A guild channel has the name `resolve_channel_category` gives it; any other has none.
    let looked_up = match shared.http.cached_serenity_ctx.get() {
        Some(ctx) => match channel.to_channel(&ctx.http).await {
            Ok(serenity::model::channel::Channel::Guild(channel)) => Ok(Some(channel.name)),
            Ok(_) => Ok(None),
            Err(_) => Err(Unnamed),
        },
        None => Ok(None),
    };
    let registered = crate::services::discord::adk_session::registered_channel_fallback_name;
    match (looked_up, registered(channel, &shared.provider)) {
        (Ok(Some(name)), _) | (_, Some(name)) => Ok(Some(name)),
        (looked_up, None) => looked_up,
    }
}

pub(in crate::services::discord) async fn start_headless_turn(
    (ctx, shared, token): (&serenity::Context, &Arc<SharedData>, &str),
    channel_id: ChannelId,
    prompt: &str,
    request_owner_name: &str,
    source: Option<&str>,
    metadata: Option<serde_json::Value>,
    channel_name_hint: Option<String>,
) -> Result<HeadlessTurnStartOutcome, HeadlessTurnStartError> {
    start_reserved_headless_turn(
        ctx,
        channel_id,
        prompt,
        request_owner_name,
        shared,
        token,
        source,
        metadata,
        channel_name_hint,
        None,
        reserve_headless_turn(),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(in crate::services::discord) async fn start_reserved_headless_turn(
    ctx: &serenity::Context,
    channel_id: ChannelId,
    prompt: &str,
    request_owner_name: &str,
    shared: &Arc<SharedData>,
    token: &str,
    source: Option<&str>,
    metadata: Option<serde_json::Value>,
    channel_name_hint: Option<String>,
    is_dm_hint: Option<bool>,
    reservation: HeadlessTurnReservation,
) -> Result<HeadlessTurnStartOutcome, HeadlessTurnStartError> {
    start_reserved_headless_turn_with_owner(
        ctx,
        channel_id,
        prompt,
        request_owner_name,
        UserId::new(1),
        shared,
        token,
        source,
        metadata,
        channel_name_hint,
        is_dm_hint,
        reservation,
    )
    .await
}
