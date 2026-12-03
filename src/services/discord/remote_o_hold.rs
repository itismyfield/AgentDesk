//! A PG execution owner may remain on a standby with no Discord history sweep.
//! Keep the source unread and mark it on Discord if it still has no completion at the deadline.
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use poise::serenity_prelude::{ChannelId, Http, MessageId};

use super::reaction_lifecycle::{ReactionAction, try_reaction_raw_once_on_channel_detailed};
use super::{ProviderKind, SharedData};

const WAIT_SECONDS: i32 = 120;
const CHECK_INTERVAL: Duration = Duration::from_secs(15);
const WARNING: char = '❗';
const IO_TIMEOUT: Duration = Duration::from_secs(3);

pub async fn remember(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    sources: &[MessageId],
) -> Result<(), sqlx::Error> {
    if sources.is_empty() {
        return Ok(());
    }
    let pool = shared
        .pg_pool
        .as_ref()
        .ok_or_else(|| sqlx::Error::Protocol("PG unavailable for O hold".into()))?;
    sqlx::query(
        "INSERT INTO discord_remote_o_holds (provider, token_hash, channel_id, source_id, deadline)
         SELECT $1, $2, $3, source_id, NOW() + make_interval(secs => $5::INT)
         FROM unnest($4::text[]) AS sources(source_id)
         ON CONFLICT DO NOTHING",
    )
    .bind(provider.as_str())
    .bind(&shared.token_hash)
    .bind(channel.get().to_string())
    .bind(
        sources
            .iter()
            .map(|source| source.get().to_string())
            .collect::<Vec<_>>(),
    )
    .bind(WAIT_SECONDS)
    .execute(pool)
    .await?;
    Ok(())
}

/// Native O turns can complete without a replay receipt. Retain their exact source evidence
/// across gateway handback as well as on the node that completed the turn.
pub(super) async fn record_completion(
    shared: &SharedData,
    channel: ChannelId,
    primary: MessageId,
    sources: &[u64],
) {
    let Some(pool) = shared.pg_pool.as_ref() else {
        return;
    };
    let managed = crate::services::tui_o::cutover::boot_snapshot()
        .is_some_and(|boot| boot.execution(channel.get()).is_some());
    if !managed {
        return;
    }
    let sources: Vec<_> = std::iter::once(primary.get())
        .chain(sources.iter().copied())
        .map(|source| source.to_string())
        .collect();
    let update = sqlx::query(
        "UPDATE discord_remote_o_holds SET completed = TRUE
         WHERE provider = $1 AND token_hash = $2 AND channel_id = $3
           AND source_id = ANY($4) AND NOT completed AND NOT closed",
    )
    .bind(shared.provider.as_str())
    .bind(&shared.token_hash)
    .bind(channel.get().to_string())
    .bind(sources)
    .execute(pool);
    match tokio::time::timeout(IO_TIMEOUT, update).await {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => {
            tracing::warn!(%channel, %error, "could not record completion of a remote O hold");
        }
        Err(_) => tracing::warn!(%channel, "remote O hold completion timed out"),
    }
}

pub fn spawn(http: Arc<Http>, shared: Arc<SharedData>, provider: ProviderKind) {
    if shared.pg_pool.is_none() || !matches!(provider, ProviderKind::Claude | ProviderKind::Codex) {
        return;
    }
    super::task_supervisor::spawn_observed("remote_o_holds", async move {
        while !shared
            .restart
            .shutting_down
            .load(std::sync::atomic::Ordering::Acquire)
        {
            if let Err(error) = sweep(&http, &shared, &provider, Utc::now()).await {
                tracing::warn!(provider = provider.as_str(), %error, "remote O hold sweep deferred");
            }
            tokio::time::sleep(CHECK_INTERVAL).await;
        }
    });
}

pub async fn sweep(
    http: &Http,
    shared: &SharedData,
    provider: &ProviderKind,
    now: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    let Some(pool) = shared.pg_pool.as_ref() else {
        return Ok(());
    };
    // Lock one source across each bounded Discord request. A lost response can be retried:
    // Discord stores a single reaction per bot, emoji and source, even across gateway handback.
    // The home may have committed the turn before this gateway discovered the hold.
    for _ in 0..32 {
        let mut tx = pool.begin().await?;
        let row = sqlx::query_as::<_, (String, String, bool)>(
            "SELECT channel_id, source_id, settled
             FROM discord_remote_o_holds h
             CROSS JOIN LATERAL (SELECT h.completed OR EXISTS (
                 SELECT 1 FROM intake_outbox r WHERE r.provider = h.provider
                   AND r.channel_id = h.channel_id AND r.replay_disposition = 'classified_normal'
                   AND r.replay_source_message_ids @> ARRAY[h.source_id]
             ) OR EXISTS (
                 SELECT 1 FROM turns t
                 WHERE t.turn_id = 'discord:' || h.channel_id || ':' || h.source_id
                   AND t.terminal_outcome = 'completed'
                 UNION ALL
                 SELECT 1 FROM turns_archive t
                 WHERE t.turn_id = 'discord:' || h.channel_id || ':' || h.source_id
                   AND t.terminal_outcome = 'completed'
             ) AS settled) evidence
             WHERE h.provider = $1 AND h.token_hash = $2
               AND NOT h.closed
               AND (h.retry_at IS NULL OR h.retry_at <= $3)
               AND (evidence.settled OR (NOT h.warned AND h.deadline <= $3))
             ORDER BY h.deadline LIMIT 1 FOR UPDATE OF h SKIP LOCKED",
        )
        .bind(provider.as_str())
        .bind(&shared.token_hash)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((channel, source, settled)) = row else {
            break;
        };
        use HoldUpdate::{Close, Retry, Warned};
        let mutate = if let (Ok(channel_id), Ok(source_id)) = (channel.parse(), source.parse()) {
            // A successful PUT can outlive a failed PG commit, so clear even without h.warned.
            let action = if settled {
                ReactionAction::Remove
            } else {
                ReactionAction::Add
            };
            let reaction = try_reaction_raw_once_on_channel_detailed(
                http, channel_id, source_id, WARNING, action,
            );
            match tokio::time::timeout(IO_TIMEOUT, reaction).await {
                Ok(Ok(())) if settled => Close,
                Ok(Ok(())) => Warned,
                Ok(Err(error)) if matches!(error.discord_code(), Some(10003 | 10008)) => Close,
                Ok(Err(error))
                    if !settled && matches!(error.discord_code(), Some(50001 | 50013 | 30010)) =>
                {
                    tracing::warn!(%channel, %source, %error, "remote O hold warning rejected");
                    Close
                }
                Ok(Err(error)) => {
                    tracing::warn!(%channel, %source, %error, "remote O hold reaction deferred");
                    Retry
                }
                Err(_) => {
                    tracing::warn!(%channel, %source, "remote O hold reaction timed out");
                    Retry
                }
            }
        } else {
            tracing::warn!(%channel, %source, "invalid remote O hold source");
            Close
        };
        let statement = match mutate {
            // Keep the source key so a delayed gateway replay cannot open a second hold.
            Close => {
                "UPDATE discord_remote_o_holds SET closed = TRUE
                WHERE provider = $1 AND token_hash = $2 AND channel_id = $3 AND source_id = $4"
            }
            Warned => {
                "UPDATE discord_remote_o_holds SET warned = TRUE
                WHERE provider = $1 AND token_hash = $2 AND channel_id = $3 AND source_id = $4"
            }
            Retry => {
                "UPDATE discord_remote_o_holds SET retry_at = NOW() + INTERVAL '30 seconds'
                WHERE provider = $1 AND token_hash = $2 AND channel_id = $3 AND source_id = $4"
            }
        };
        sqlx::query(statement)
            .bind(provider.as_str())
            .bind(&shared.token_hash)
            .bind(channel)
            .bind(source)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
    }
    Ok(())
}

enum HoldUpdate {
    Close,
    Warned,
    Retry,
}
