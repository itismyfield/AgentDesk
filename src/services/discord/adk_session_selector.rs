use super::legacy_session_key_from_namespaced;
use crate::services::provider::ProviderKind;
use poise::serenity_prelude as serenity;

/// Clear the stored provider session_id from DB for a given session_key.
/// Called when the user runs /clear so the next turn doesn't resume a dead session.
pub async fn clear_provider_session_id(session_key: &str, _api_port: u16) {
    if let Err(err) = super::super::internal_api::clear_session_id(session_key).await {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::warn!("  [{ts}] ⚠ clear_provider_session_id failed: {err}");
    }

    if let Some(legacy_key) = legacy_session_key_from_namespaced(session_key) {
        let _ = super::super::internal_api::clear_session_id(&legacy_key).await;
    }
}

pub async fn finish_provider_reset(
    pool: Option<&sqlx::PgPool>,
    api_port: u16,
    key: &str,
    close_row: bool,
) -> Result<(), String> {
    let Some(pool) = pool else {
        clear_provider_session_id(key, api_port).await;
        return Ok(());
    };
    let clear = crate::db::dispatched_sessions::clear_session_id_by_key_pg;
    let affected = clear(pool, key, close_row).await?;
    if (!close_row || affected == 0)
        && let Some(legacy_key) = legacy_session_key_from_namespaced(key)
    {
        clear(pool, &legacy_key, close_row).await?;
    }
    Ok(())
}

/// Save a provider session selector to DB so it survives dcserver restarts.
/// The executable selector stays in the legacy `claude_session_id` column for
/// compatibility, while the raw observed provider session id travels through
/// `session_id` and is persisted separately by the server route.
pub async fn save_provider_session_id(
    session_key: &str,
    session_id: &str,
    raw_provider_session_id: Option<&str>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    _api_port: u16,
) {
    let body = provider_session_body(
        session_key,
        session_id,
        raw_provider_session_id,
        provider,
        channel_id,
    );
    if let Err(err) = super::super::internal_api::hook_session(body).await {
        tracing::warn!(error = %err, "save_provider_session_id failed");
    }
}

fn provider_session_body(
    session_key: &str,
    session_id: &str,
    raw_provider_session_id: Option<&str>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
) -> crate::services::dispatched_sessions::HookSessionBody {
    crate::services::dispatched_sessions::HookSessionBody {
        session_key: session_key.to_string(),
        instance_id: None,
        agent_id: None,
        status: None,
        provider: Some(provider.as_str().to_string()),
        session_info: None,
        name: None,
        model: None,
        tokens: None,
        cwd: None,
        dispatch_id: None,
        thread_channel_id: None,
        claude_session_id: Some(session_id.to_string()),
        session_id: raw_provider_session_id.map(str::to_string),
        channel_id: Some(channel_id.get().to_string()),
        parent_channel_id: super::super::session_runtime::known_thread_parent(channel_id)
            .map(|id| id.to_string()),
        identity_kind: None,
        discord_token_hash: None,
        turn_start_nonce: None,
        dispatched_origin: None,
    }
}

pub(in crate::services::discord) async fn save_headless_selector(
    pool: &sqlx::PgPool,
    shared: &super::super::SharedData,
    (channel, generation): (serenity::ChannelId, u64),
    provider: &ProviderKind,
    key: &str,
    selector: &str,
    raw: Option<&str>,
) -> Result<(), String> {
    use crate::db::dispatched_session_canonical_identity::{
        CanonicalSessionIdentity, SessionIdentityKind, begin_hook_session_pg,
    };
    let id = channel.get().to_string();
    let identity = CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: &shared.token_hash,
        channel_id: &id,
    };
    let params = crate::db::dispatched_sessions::HookSessionUpsert {
        session_key: key,
        provider: provider.as_str(),
        status: crate::db::session_status::normalize_incoming_session_status(None),
        channel_id: Some(&id),
        claude_session_id: Some(selector),
        raw_provider_session_id: raw,
        instance_id: None,
        agent_id: None,
        session_info: None,
        model: None,
        tokens: None,
        cwd: None,
        active_dispatch_id: None,
        thread_channel_id: None,
        turn_start_nonce: None,
        dispatched_origin: false,
    };
    let (tx, _) = begin_hook_session_pg(pool, params, Some(identity), None, None, None)
        .await
        .map_err(|error| format!("{error:?}"))?;
    let current = shared
        .core
        .lock()
        .await
        .sessions
        .get(&channel)
        .is_some_and(|session| {
            session.selector_generation == generation
                && session.session_id.as_deref() == Some(selector)
        });
    if current {
        tx.commit().await
    } else {
        tx.rollback().await
    }
    .map_err(|error| error.to_string())
}
