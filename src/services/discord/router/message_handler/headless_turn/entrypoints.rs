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
    let reservation = if context["preserve_prompt_whitespace"] == true {
        reservation.preserving_prompt_whitespace()
    } else {
        reservation
    };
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

pub(super) async fn headless_session_key(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    provider: &ProviderKind,
) -> Option<String> {
    build_adk_session_key(shared, channel, provider, None).await
}

pub(in crate::services::discord::router::message_handler) async fn planned_session_key(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    provider: &ProviderKind,
    hint: Option<&str>,
    metadata: Option<&serde_json::Value>,
    cold_parent: Option<&str>,
) -> Option<String> {
    use crate::services::discord::session_locator;
    let Some(name) = hint.filter(|name| !name.trim().is_empty()) else {
        return headless_session_key(shared, channel, provider).await;
    };
    if cold_parent.is_none()
        && let Some(key) = headless_session_key(shared, channel, provider).await
    {
        return Some(key);
    }
    let logical = provider.build_tmux_session_name(name);
    let preferred = build_namespaced_session_key(&shared.token_hash, provider, &logical);
    let resolved;
    let parent = if let Some(parent) = cold_parent {
        parent
    } else if let Some(expected) = metadata_parent_channel_id(metadata) {
        let ctx = shared.http.cached_serenity_ctx.get()?;
        resolved = session_runtime::resolve_thread_parent(&ctx.http, channel).await?;
        if resolved.0 != expected {
            return None;
        }
        resolved.1.as_deref()?
    } else {
        return session_locator::channel_key(shared, provider, channel.get(), preferred).await;
    };
    if name != session_runtime::synthetic_thread_channel_name(parent, channel) {
        return None;
    }
    session_locator::verified_thread_key(shared, provider, channel.get(), preferred).await
}

#[cfg(unix)]
pub(in crate::services::discord) async fn owner_start_session_key(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    context: &serde_json::Value,
) -> Option<String> {
    planned_session_key(
        shared,
        channel,
        &shared.provider,
        context["channel_name_hint"].as_str(),
        context.get("metadata"),
        None,
    )
    .await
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
        let takes_pane = provider.supports_tui_hosting();
        return match channel_name {
            Err(unnamed) if takes_pane => Err(unnamed),
            _ => Ok(None),
        };
    }
    let key = headless_session_key(shared, channel, provider).await;
    crate::services::discord::session_locator::headless_registration(&mut pane, key.as_deref());
    Ok(pane.map(|pane| (pane, true)))
}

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
    use adk_runtime::services::discord_http::admitted;
    let ctx = shared.http.cached_serenity_ctx.get();
    let cached = || {
        let cache = &ctx?.cache;
        cache.guilds().into_iter().find_map(|guild| {
            let guild = cache.guild(guild)?;
            let thread = || guild.threads.iter().find(|thread| thread.id == channel);
            let found = guild.channels.get(&channel).or_else(thread)?;
            Some(found.name.clone())
        })
    };
    if let Some(name) = named.or(hint).or_else(cached) {
        return Ok(Some(name));
    }
    let looked_up = match ctx {
        Some(ctx) => match admitted(channel.to_channel(&ctx.http)).await {
            Ok(channel) => Ok(channel.guild().map(|channel| channel.name)),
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
