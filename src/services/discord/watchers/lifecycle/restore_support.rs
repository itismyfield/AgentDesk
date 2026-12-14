use super::*;

/// Resolve a restored session's persisted cwd (worktree) from the `sessions`
/// table, scoped to the unique Discord `channel_id`.
///
/// #3207 (part 2) P0-b: `session_key` derives from the sanitized/truncated
/// channel NAME, so name-colliding channels would resolve EACH OTHER's
/// persisted cwd straight into the restored runtime state. The
/// `channel_id = $2` predicate is the cross-channel guard; legacy NULL
/// `channel_id` rows are intentionally NOT reused (that is exactly the hazard
/// being closed — reuse self-heals on the next turn once the row is stamped).
pub(crate) fn load_restored_session_cwd(
    pg_pool: Option<&sqlx::PgPool>,
    session_keys: &[String],
    channel_id: u64,
) -> Option<String> {
    if let Some(pg_pool) = pg_pool {
        let session_keys = session_keys.to_vec();
        let channel_id = channel_id.to_string();
        return crate::utils::async_bridge::block_on_pg_result(
            pg_pool,
            move |pool| async move {
                for session_key in session_keys {
                    let path = sqlx::query_scalar::<_, String>(
                        "SELECT cwd FROM sessions \
                         WHERE session_key = $1 AND channel_id = $2 LIMIT 1",
                    )
                    .bind(&session_key)
                    .bind(&channel_id)
                    .fetch_optional(&pool)
                    .await
                    .map_err(|error| format!("load tmux restore cwd {session_key}: {error}"))?;
                    if let Some(path) =
                        path.filter(|path| !path.is_empty() && std::path::Path::new(path).is_dir())
                    {
                        return Ok(Some(path));
                    }
                }
                Ok(None)
            },
            |message| message,
        )
        .ok()
        .flatten();
    }

    let _ = (session_keys, channel_id);
    None
}

pub(crate) fn load_restored_provider_session_id(
    pg_pool: Option<&sqlx::PgPool>,
    token_hash: &str,
    provider: &ProviderKind,
    channel_name: &str,
    channel_id: u64,
) -> Option<String> {
    let tmux_name = provider.build_tmux_session_name(channel_name);
    let session_keys = super::super::super::session_locator::candidates(
        pg_pool,
        token_hash,
        provider,
        &tmux_name,
        Some(channel_id),
    )
    .ok()?;

    if let Some(pg_pool) = pg_pool {
        let session_keys = session_keys.clone();
        let provider_name = provider.as_str().to_string();
        return crate::utils::async_bridge::block_on_pg_result(
            pg_pool,
            move |pool| async move {
                for session_key in session_keys {
                    let session_id = sqlx::query_scalar::<_, Option<String>>(
                        "SELECT claude_session_id
                         FROM sessions
                         WHERE session_key = $1 AND provider = $2
                         LIMIT 1",
                    )
                    .bind(&session_key)
                    .bind(&provider_name)
                    .fetch_optional(&pool)
                    .await
                    .map_err(|error| format!("load tmux provider session {session_key}: {error}"))?
                    .flatten();
                    if let Some(session_id) = session_id.filter(|session_id| !session_id.is_empty())
                    {
                        return Ok(Some(session_id));
                    }
                }
                Ok(None)
            },
            |message| message,
        )
        .ok()
        .flatten();
    }

    let _ = session_keys;
    None
}

pub(crate) fn recovery_handled_channel_key(channel_id: u64) -> String {
    format!("recovery_handled_channel:{channel_id}")
}

pub(crate) fn watcher_has_post_work_ready_evidence(
    full_response: &str,
    tool_state: &WatcherToolState,
    _task_notification_kind: Option<TaskNotificationKind>,
) -> bool {
    !full_response.trim().is_empty() || tool_state.any_tool_used
}
