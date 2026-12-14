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

pub(in crate::services::discord) async fn finish_provider_reset(
    shared: &super::super::SharedData,
    key: &str,
    ended_nonce: Option<&str>,
) -> Result<(), String> {
    let Some(pool) = shared.pg_pool.as_ref() else {
        clear_provider_session_id(key, shared.api_port).await;
        return Ok(());
    };
    use crate::db::dispatched_sessions::clear_session_id_by_key_pg;
    let mut n = clear_session_id_by_key_pg(pool, key, ended_nonce).await?;
    if (ended_nonce.is_none() || n == 0)
        && let Some(legacy_key) = legacy_session_key_from_namespaced(key)
    {
        n += clear_session_id_by_key_pg(pool, &legacy_key, ended_nonce).await?;
    }
    (ended_nonce.is_none() || n == 1)
        .then_some(())
        .ok_or_else(|| "ended session owner changed".into())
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
