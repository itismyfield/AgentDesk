use super::legacy_session_key_from_namespaced;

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
    key: &str,
    close_row: bool,
) -> Result<Option<String>, String> {
    let Some(pool) = pool else {
        super::super::internal_api::clear_session_id(key).await?;
        if let Some(legacy) = legacy_session_key_from_namespaced(key) {
            super::super::internal_api::clear_session_id(&legacy).await?;
        }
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
