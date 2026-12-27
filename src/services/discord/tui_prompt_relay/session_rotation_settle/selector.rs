use super::*;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedLookupKey, HostedRecord, load_hosted_execution_pg,
};

enum CacheStep {
    New,
    Empty,
    Kept,
}

async fn follow_cached_selector(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    rotation: &crate::services::tui_prompt_dedupe::ClaudeSessionRotation,
) -> CacheStep {
    let (left, new) = (&rotation.left_session_ids, &rotation.new_session_id);
    let mut data = shared.core.lock().await;
    let Some(session) = data.sessions.get_mut(&channel_id) else {
        return CacheStep::Empty;
    };
    match session.session_id.clone() {
        _ if session.cleared => CacheStep::Kept,
        None => CacheStep::Empty,
        Some(cached) if cached == *new => CacheStep::New,
        Some(cached) if left.contains(&cached) => {
            session.restore_provider_session(Some(new.clone()));
            tracing::info!(
                provider = "claude",
                channel_id = channel_id.get(),
                tmux_session_name = %rotation.tmux_session_name,
                old_session_id = %cached,
                new_session_id = %new,
                "moved the channel's cached provider session to the rotated Claude session"
            );
            CacheStep::New
        }
        Some(_) => CacheStep::Kept,
    }
}

async fn channel_row(
    pool: &sqlx::PgPool,
    shared: &SharedData,
    channel_id: ChannelId,
) -> Result<Option<(i64, HostedRecord)>, String> {
    let channel = channel_id.get().to_string();
    let identity = CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: &shared.token_hash,
        channel_id: &channel,
    };
    let key = HostedLookupKey::Canonical {
        provider: ProviderKind::Claude.as_str(),
        identity,
    };
    match load_hosted_execution_pg(pool, key).await {
        HostedLookup::Found(found) => Ok(Some((found.session_id(), found.record))),
        HostedLookup::Missing => Ok(None),
        HostedLookup::Unknown(error) => Err(error),
        HostedLookup::Conflict(kind) => Err(format!("channel row conflict: {kind:?}")),
    }
}

async fn follow_channel_selector(
    runtime: &Arc<SharedData>,
    channel_id: ChannelId,
    rotation: &crate::services::tui_prompt_dedupe::ClaudeSessionRotation,
    admitted: &str,
) -> bool {
    let Ok(_transition) = runtime
        .session_transition_locks
        .lock(channel_id)
        .try_lock_owned()
    else {
        return false;
    };
    let Some(pool) = runtime.pg_pool.as_ref() else {
        return false;
    };
    let Ok(Some((row, HostedRecord::Known(execution)))) =
        channel_row(pool, runtime, channel_id).await
    else {
        return false;
    };
    if execution.execution_nonce != admitted
        || execution.owner.logical_key != rotation.tmux_session_name
    {
        return false;
    }
    if matches!(
        follow_cached_selector(runtime, channel_id, rotation).await,
        CacheStep::Kept
    ) {
        return true;
    }
    let new = rotation.new_session_id.as_str();
    let moved = crate::db::dispatched_sessions::rotation_selector::move_provider_selector_pg;
    let Err(error) = moved(pool, row, &rotation.left_session_ids, new).await else {
        return true;
    };
    tracing::warn!(
        provider = "claude",
        channel_id = channel_id.get(),
        tmux_session_name = %rotation.tmux_session_name,
        new_session_id = new,
        error,
        "stored provider selector did not move to the rotated Claude session; retrying"
    );
    false
}

async fn channel_runtime(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
) -> Option<Arc<SharedData>> {
    match shared.health_registry.upgrade() {
        Some(registry) => {
            registry
                .shared_for_provider_on_channel(&ProviderKind::Claude, channel_id)
                .await
        }
        None => Some(shared.clone()),
    }
}

pub(super) async fn follow_hosted_rotation_selector(
    shared: &Arc<SharedData>,
    rotation: &crate::services::tui_prompt_dedupe::ClaudeSessionRotation,
) {
    let tmux = rotation.tmux_session_name.as_str();
    let dedupe = crate::services::tui_prompt_dedupe::hosted_listing;
    let (false, Some((nonce, true))) = (rotation.selector_followed, dedupe(tmux)) else {
        return;
    };
    let Some(channel) = crate::services::tui_prompt_dedupe::owner_channel_for_tmux_session(tmux)
    else {
        return;
    };
    let channel_id = ChannelId::new(channel);
    let Some(runtime) = channel_runtime(shared, channel_id).await else {
        return;
    };
    if follow_channel_selector(&runtime, channel_id, rotation, &nonce).await {
        let mark = crate::services::tui_prompt_dedupe::mark_claude_rotation_selector_followed;
        mark(tmux, &rotation.new_session_id);
    }
}

pub(in crate::services::discord) async fn follow_pending_rotation_selector(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    tmux_session_name: &str,
) -> Option<String> {
    let rotation =
        crate::services::tui_prompt_dedupe::claude_session_rotation_for_tmux(tmux_session_name)?;
    let step = follow_cached_selector(shared, channel_id, &rotation).await;
    matches!(step, CacheStep::New).then_some(rotation.new_session_id)
}
