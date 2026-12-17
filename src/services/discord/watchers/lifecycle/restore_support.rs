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
pub(crate) async fn load_restored_session_cwd(
    pg_pool: Option<&sqlx::PgPool>,
    session_keys: &[String],
    channel_id: u64,
) -> Option<String> {
    let pool = pg_pool?;
    let channel_id = channel_id.to_string();
    for session_key in session_keys {
        let path = sqlx::query_scalar::<_, String>(
            "SELECT cwd FROM sessions WHERE session_key = $1 AND channel_id = $2 LIMIT 1",
        )
        .bind(session_key)
        .bind(&channel_id)
        .fetch_optional(pool)
        .await
        .ok()?;
        if let Some(path) =
            path.filter(|path| !path.is_empty() && std::path::Path::new(path).is_dir())
        {
            return Some(path);
        }
    }
    None
}

pub(crate) async fn load_restored_provider_session_id(
    pg_pool: Option<&sqlx::PgPool>,
    session_keys: &[String],
    provider: &ProviderKind,
) -> Option<String> {
    let pool = pg_pool?;
    for session_key in session_keys {
        let session_id = sqlx::query_scalar::<_, Option<String>>(
            "SELECT claude_session_id
             FROM sessions
             WHERE session_key = $1 AND provider = $2
             LIMIT 1",
        )
        .bind(session_key)
        .bind(provider.as_str())
        .fetch_optional(pool)
        .await
        .ok()?
        .flatten();
        if let Some(session_id) = session_id.filter(|session_id| !session_id.is_empty()) {
            return Some(session_id);
        }
    }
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
