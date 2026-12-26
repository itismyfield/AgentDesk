use sqlx::PgPool;

#[derive(Clone, Debug)]
pub(in crate::server) struct PendingMessageOutboxRow {
    pub(in crate::server) id: i64,
    pub(in crate::server) target: String,
    pub(in crate::server) content: String,
    pub(in crate::server) bot: String,
    pub(in crate::server) source: String,
    pub(in crate::server) reason_code: Option<String>,
    pub(in crate::server) session_key: Option<String>,
    pub(in crate::server) retry_count: i64,
    pub(in crate::server) attachment: Result<
        Option<std::sync::Arc<crate::services::message_outbox::StoredOutboxAttachment>>,
        &'static str,
    >,
    pub(in crate::server) claim_owner: String,
    pub(in crate::server) claimed_at: chrono::DateTime<chrono::Utc>,
}

const MESSAGE_OUTBOX_RETRY_BACKOFF_SECS: [i64; 4] = [60, 300, 900, 3600];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::server) enum MessageOutboxFailureAction {
    Retry { retry_count: i64, backoff_secs: i64 },
    Fail { retry_count: i64 },
}

pub(in crate::server) fn message_outbox_failure_action(
    retry_count: i64,
) -> MessageOutboxFailureAction {
    let backoff = usize::try_from(retry_count)
        .unwrap_or(0)
        .min(MESSAGE_OUTBOX_RETRY_BACKOFF_SECS.len());
    let retry_count = retry_count.saturating_add(1);
    match MESSAGE_OUTBOX_RETRY_BACKOFF_SECS.get(backoff) {
        Some(&backoff_secs) => MessageOutboxFailureAction::Retry {
            retry_count,
            backoff_secs,
        },
        None => MessageOutboxFailureAction::Fail { retry_count },
    }
}

pub(in crate::server) async fn settle_outbox_lease_pg(
    pool: &PgPool,
    row: &PendingMessageOutboxRow,
    failure: Option<(&str, MessageOutboxFailureAction)>,
) -> bool {
    let (status, error_text, retry_count, backoff_secs) = match failure {
        None => ("sent", None, 0, None),
        Some((error, MessageOutboxFailureAction::Fail { retry_count })) => {
            ("failed", Some(error), retry_count, None)
        }
        Some((
            error,
            MessageOutboxFailureAction::Retry {
                retry_count,
                backoff_secs,
            },
        )) => ("pending", Some(error), retry_count, Some(backoff_secs)),
    };
    let update = sqlx::query(
        "UPDATE message_outbox
            SET status = CASE WHEN $4='failed' AND starts_with(reason_code,'remote_agent.') THEN 'held' ELSE $4 END,
                dedupe_expires_at = CASE WHEN $4='failed' AND starts_with(reason_code,'remote_agent.') THEN NULL ELSE dedupe_expires_at END,
                sent_at = CASE WHEN $4 = 'sent' THEN NOW() ELSE sent_at END,
                attachment_filename = CASE WHEN $4 <> 'sent' THEN attachment_filename END,
                attachment_content_type = CASE WHEN $4 <> 'sent' THEN attachment_content_type END,
                attachment_data = CASE WHEN $4 <> 'sent' THEN attachment_data END,
                error = $5,
                retry_count = $6,
                next_attempt_at = NOW() + ($7::bigint * INTERVAL '1 second'),
                claimed_at = NULL,
                claim_owner = NULL
          WHERE id = $1
            AND claim_owner = $2
            AND claimed_at = $3",
    )
    .bind(row.id)
    .bind(&row.claim_owner)
    .bind(row.claimed_at)
    .bind(status)
    .bind(error_text)
    .bind(retry_count)
    .bind(backoff_secs);
    let result: anyhow::Result<_> = async {
        if status != "failed" || row.reason_code.as_deref() != Some("remote_agent.publish") {
            return Ok(update.execute(pool).await?);
        }
        let mut tx = pool.begin().await?;
        let done = update.execute(&mut *tx).await?;
        if done.rows_affected() == 1 {
            adk_runtime::services::remote_agent_mailbox::publication_unknown(&mut tx, row.id)
                .await?;
        }
        tx.commit().await?;
        Ok(done)
    }
    .await;
    let held = matches!(&result, Ok(done) if done.rows_affected() > 0);
    if !held {
        tracing::warn!(
            outbox_id = row.id,
            claim_owner = %row.claim_owner,
            claimed_at = %row.claimed_at,
            status,
            error = ?result.err(),
            "[outbox] claimed row was not settled"
        );
    }
    held
}

pub(in crate::server) async fn release_session(
    pg_pool: &PgPool,
    row: &PendingMessageOutboxRow,
    error_text: &str,
) {
    if !is_terminal_turn_delivery_outbox_source(&row.source) {
        return;
    }
    let Some(channel_id_str) = row.target.strip_prefix("channel:") else {
        return;
    };
    let released_sessions =
        match release_session_for_terminal_outbox_failure(pg_pool, channel_id_str, row.id).await {
            Ok(count) => count,
            Err(error) => {
                tracing::warn!(
                    target: "agentdesk::server",
                    "[outbox] failed to release session for channel {} after msg {} failure: {}",
                    channel_id_str,
                    row.id,
                    error,
                );
                0
            }
        };
    tracing::warn!(
        target: "agentdesk::server",
        "[outbox] ❌ permanent delivery failure for channel {} (msg {}, released_sessions={}): {}",
        channel_id_str,
        row.id,
        released_sessions,
        error_text,
    );
}

pub(in crate::server) fn is_terminal_turn_delivery_outbox_source(source: &str) -> bool {
    matches!(source, "headless_turn" | "turn_bridge_tmux_handoff")
}

async fn release_session_for_terminal_outbox_failure(
    pg_pool: &PgPool,
    channel_id_str: &str,
    outbox_id: i64,
) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        "WITH lock_guard AS (
            SELECT pg_advisory_xact_lock(1752, hashtext($1))
         ),
         failed_outbox AS (
            SELECT id, session_key
              FROM message_outbox
             WHERE id = $2
         )
         UPDATE sessions
            SET status = 'idle',
                active_turn_delivery_outbox_id = NULL
           FROM failed_outbox, lock_guard
          WHERE sessions.thread_channel_id = $1
            AND sessions.status IN ('turn_active', 'working')
            AND sessions.active_turn_delivery_outbox_id = failed_outbox.id
            AND (
                failed_outbox.session_key IS NULL
                OR failed_outbox.session_key = ''
                OR sessions.session_key = failed_outbox.session_key
            )",
    )
    .bind(channel_id_str)
    .bind(outbox_id)
    .execute(pg_pool)
    .await?;

    Ok(result.rows_affected())
}
