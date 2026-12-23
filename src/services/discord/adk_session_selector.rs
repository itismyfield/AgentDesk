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
) -> Result<Option<String>, String> {
    let Some(pool) = pool else {
        clear_provider_session_id(key, api_port).await;
        return Ok(None);
    };
    let clear = crate::db::dispatched_sessions::reset_provider_session_pg;
    let affected = clear(pool, key, close_row).await?;
    let cleared = |row: crate::db::dispatched_sessions::SelectorClear| row.shared.or(row.raw);
    let found = affected.is_some();
    let previous = affected.and_then(cleared);
    if (!close_row || !found)
        && let Some(legacy_key) = legacy_session_key_from_namespaced(key)
    {
        return Ok(previous.or(clear(pool, &legacy_key, close_row).await?.and_then(cleared)));
    }
    Ok(previous)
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
    (token_hash, channel): (&str, serenity::ChannelId),
    current: impl std::future::Future<Output = bool>,
    provider: &ProviderKind,
    key: &str,
    selector: &str,
    raw: Option<&str>,
) -> Result<(), String> {
    let tx = crate::db::dispatched_sessions::begin_selector_save(
        pool,
        key,
        provider.as_str(),
        token_hash,
        &channel.get().to_string(),
        selector,
        raw,
    )
    .await?;
    if current.await {
        tx.commit().await
    } else {
        tx.rollback().await
    }
    .map_err(|error| error.to_string())
}
