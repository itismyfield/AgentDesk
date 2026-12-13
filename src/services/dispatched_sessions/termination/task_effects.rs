use crate::db::dispatched_sessions::{RetryDispatchMeta, termination as termination_db};
use serde_json::json;

pub(in super::super) const FORCE_KILL_RETRY_LIMIT: i64 = 5;

/// The dispatch outcome of a force-kill whose session is disconnected: the retry created through
/// the origin dispatch's single writer, or the dispatch failed and why no retry was made.
pub(in super::super) async fn fail_or_retry(
    pool: &sqlx::PgPool,
    session_key: &str,
    retry_meta: Option<RetryDispatchMeta>,
) -> Result<(Option<String>, Option<&'static str>), String> {
    let (mut retry_dispatch_id, mut retry_skipped_reason) = (None, None);
    if let Some(RetryDispatchMeta {
        origin_dispatch_id,
        card_id,
        to_agent_id,
        dispatch_type,
        title,
        context,
        retry_count,
    }) = retry_meta
    {
        if retry_count >= FORCE_KILL_RETRY_LIMIT {
            if let Err(error) = termination_db::fail_force_killed_dispatch_without_retry_pg(
                pool,
                &origin_dispatch_id,
                Some(session_key),
                crate::dispatch::set_dispatch_status_on_pg_boxed,
            )
            .await
            {
                return Err(error);
            }
            retry_skipped_reason = Some("retry_limit_reached");
            tracing::warn!(
                "[force-kill] retry dispatch skipped for card {}: retry_count={} limit={}",
                card_id,
                retry_count,
                FORCE_KILL_RETRY_LIMIT
            );
        } else {
            let ctx: serde_json::Value = context
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_else(|| json!({}));

            let meta = RetryDispatchMeta {
                origin_dispatch_id,
                card_id,
                to_agent_id,
                dispatch_type,
                title,
                context: Some(ctx.to_string()),
                retry_count,
            };
            match crate::services::auto_queue::transactions::create_retry_dispatch_pg(pool, &meta)
                .await
            {
                Ok(new_id) => {
                    crate::services::dispatches::wait_queue::spawn_cached_constraint_release_wake(
                        pool.clone(),
                        "constraint_release",
                        meta.origin_dispatch_id.clone(),
                        "dispatch_terminal_status",
                    );
                    retry_dispatch_id = Some(new_id);
                }
                Err(e) => {
                    if let Err(fallback_error) =
                        termination_db::fail_force_killed_dispatch_without_retry_pg(
                            pool,
                            &meta.origin_dispatch_id,
                            Some(session_key),
                            crate::dispatch::set_dispatch_status_on_pg_boxed,
                        )
                        .await
                    {
                        return Err(format!(
                            "retry creation failed: {e}; standalone dispatch failure also failed: {fallback_error}"
                        ));
                    }
                    tracing::warn!(
                        "[force-kill] retry dispatch creation via postgres path failed for card {}: {e}",
                        meta.card_id
                    );
                }
            }
        }
    }
    Ok((retry_dispatch_id, retry_skipped_reason))
}

/// Whether the agent's auto-queue is woken: only when no retry was created or skipped.
pub(in super::super) fn activates_auto_queue(
    retry_dispatch_id: Option<&str>,
    retry_skipped_reason: Option<&str>,
) -> bool {
    retry_dispatch_id.is_none() && retry_skipped_reason.is_none()
}

#[cfg(test)]
mod retry_wake_tests;
