use super::*;

#[allow(clippy::too_many_arguments)]
pub async fn start_reserved_headless_turn_with_owner(
    ctx: &TurnIo,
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
        &mut None,
        false,
    ))
    .await
}

pub async fn start_owner_headless(
    (ctx, shared, token): (&TurnIo, &Arc<SharedData>, &str),
    channel: ChannelId,
    (prompt, context): (&str, &serde_json::Value),
    owner: &mut Option<super::super::OwnerTurn>,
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
        owner
            .as_ref()
            .ok_or_else(HeadlessTurnStartError::original_start_deferred)?
            .claim()
            .front()
            .1
            .message_id,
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
        owner,
        false,
    ))
    .await
}

pub(in crate::services::chat::input::start) async fn planned_session_key(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    provider: &ProviderKind,
    hint: Option<&str>,
    metadata: Option<&serde_json::Value>,
    cold_parent: Option<&str>,
) -> Option<String> {
    use crate::services::chat::{actions::session::resume_key::resume_key, session_locator};
    let Some(name) = hint.filter(|name| !name.trim().is_empty()) else {
        return resume_key(shared, channel, provider).await;
    };
    if cold_parent.is_none()
        && let Some(key) = build_adk_session_key(shared, channel, provider, None).await
    {
        return Some(key);
    }
    let logical = provider.build_tmux_session_name(name);
    let preferred = build_namespaced_session_key(&shared.token_hash, provider, &logical);
    let resolved;
    let parent = if let Some(parent) = cold_parent {
        parent
    } else if let Some(expected) = metadata_parent_channel_id(metadata) {
        let io = shared.turn_io()?;
        resolved = session_runtime::resolve_thread_parent(&io, channel).await?;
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
pub async fn owner_start_session_key(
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

#[derive(Debug)]
pub struct Unnamed;

pub async fn owner_start_pane(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    context: &serde_json::Value,
) -> Result<Option<(String, bool)>, Unnamed> {
    let hint = context["channel_name_hint"].as_str().map(str::to_owned);
    let channel_name = start_channel_name(shared, channel, hint).await;
    let named = channel_name.as_ref().ok().and_then(Option::as_deref);
    let provider = &shared.provider;
    let takes_pane = provider.supports_tui_hosting();
    let mut pane = named
        .filter(|_| takes_pane)
        .map(|name| provider.build_tmux_session_name(name));
    if pane.is_none() {
        return match channel_name {
            Err(unnamed) if takes_pane => Err(unnamed),
            _ => Ok(None),
        };
    }
    let key = build_adk_session_key(shared, channel, provider, None).await;
    crate::services::chat::session_locator::headless_registration(&mut pane, key.as_deref());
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
    let stream = matches!(shared.provider, ProviderKind::Claude | ProviderKind::Codex);
    let given = if stream {
        hint.or(named)
    } else {
        named.or(hint)
    };
    if given.is_some() {
        return Ok(given);
    }
    if let Some(cache) = shared.http.channel_cache()
        && let Some(info) = (cache.info)(channel)
    {
        if stream && info.kind == crate::domain::channel::ChannelKind::Thread {
            let id = info.parent_id.filter(|id| *id != channel).ok_or(Unnamed)?;
            let parent = match (cache.category)(info.guild_id, id) {
                Some(name) => Some(name),
                None => match shared.turn_io() {
                    Some(io) => session_runtime::resolve_channel_name(&io, id)
                        .await
                        .ok()
                        .flatten(),
                    None => None,
                },
            }
            .unwrap_or_else(|| id.to_string());
            return Ok(Some(session_runtime::synthetic_thread_channel_name(
                &parent, channel,
            )));
        }
        return Ok(Some(info.name));
    }
    let looked_up = match shared.turn_io() {
        Some(io) if stream => session_runtime::fallback_channel_name(&io, channel)
            .await
            .map_err(|_| Unnamed),
        Some(io) => {
            use crate::services::chat::shared_state::channel::{ChannelRead, ReadMode};
            match (io.read)(channel, ReadMode::Direct).await {
                Ok(ChannelRead::Guild(info, _)) => Ok(Some(info.name)),
                Ok(_) => Ok(None),
                Err(_) => Err(Unnamed),
            }
        }
        None => Ok(None),
    };
    let registered = crate::services::chat::adk_session::registered_channel_fallback_name;
    match (looked_up, registered(channel, &shared.provider)) {
        (Ok(Some(name)), _) | (_, Some(name)) => Ok(Some(name)),
        (looked_up, None) => looked_up,
    }
}

pub async fn start_headless_turn(
    (ctx, shared, token): (&TurnIo, &Arc<SharedData>, &str),
    channel_id: ChannelId,
    prompt: &str,
    request_owner_name: &str,
    source: Option<&str>,
    metadata: Option<serde_json::Value>,
    channel_name_hint: Option<String>,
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
        None,
        reserve_headless_turn(),
    )
    .await
}
