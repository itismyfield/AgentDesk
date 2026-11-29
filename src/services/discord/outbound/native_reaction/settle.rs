//! Advance a reaction only after its whole run has durable posting evidence.

use super::{
    super::{
        o_delivery_evidence,
        o_delivery_manifest::{self as manifest, Proof, Query, RawCloser},
    },
    store::{Expiry, Locked, State, Work},
};
use crate::services::{
    discord::{
        SharedData,
        serenity::{ChannelId, MessageId},
        turn_view_reconciler::{self, TurnViewTerminalMark, TurnViewTerminalOutcome},
    },
    provider::ProviderKind,
    tui_o::writer::DiscordPort,
};
use std::{path::Path, sync::Arc};
use tokio::time::Instant;

async fn prove(
    root: &Path,
    shared: &SharedData,
    port: &impl DiscordPort,
    work: &Work,
    now: u64,
    deadline: Instant,
) -> Option<(u64, TurnViewTerminalMark)> {
    let (build_root, work) = (root.to_path_buf(), work.clone());
    let plan = tokio::time::timeout_at(
        deadline,
        tokio::task::spawn_blocking(move || {
            let raw = work.raw.as_ref().map(|witness| RawCloser {
                range: work.closer_range,
                witness,
                execution_nonce: &work.source.execution_nonce,
            });
            let plan = manifest::build_terminal(
                &build_root,
                Query {
                    provider: &ProviderKind::Claude,
                    channel: work.channel,
                    path: &work.source.path,
                    file: work.source.file,
                    range: work.range,
                },
                deadline,
                Proof::Native(raw),
            )?;
            (plan.completed && plan.source.session_id == work.source.session).then_some(plan)
        }),
    )
    .await
    .ok()?
    .ok()??;
    let mark = if plan.failed {
        TurnViewTerminalMark::Failed
    } else {
        TurnViewTerminalMark::Completed
    };
    let posted_ms = if plan.body.trim().is_empty() && plan.pieces.is_empty() {
        now
    } else {
        o_delivery_evidence::episode(root, shared.pg_pool.as_ref(), port, &plan, deadline)
            .await?
            .posted_ms
    };
    Some((posted_ms, mark))
}

/// Reopen under the work lock so wakes, ticks and publication retries see one transition.
pub(in crate::services::discord) async fn advance(
    root: &Path,
    path: &Path,
    shared: &Arc<SharedData>,
    port: &impl DiscordPort,
    now: u64,
    deadline: Instant,
    publication_hint: bool,
) -> Result<(), String> {
    let (lock_root, path) = (root.to_path_buf(), path.to_path_buf());
    let Some(mut record) = tokio::task::spawn_blocking(move || Locked::open(&lock_root, &path))
        .await
        .map_err(|error| error.to_string())??
    else {
        return Ok(());
    };
    if let Some(reason) = record.work.expiry(now) {
        let (channel, primary) = (record.work.channel, record.work.primary);
        record.work.state = State::Expired { at_ms: now, reason };
        record = record.save().await?;
        match reason {
            Expiry::Unposted => tracing::warn!(
                channel,
                primary,
                "native reaction expired before posting proof"
            ),
            Expiry::Reaction => tracing::error!(
                channel,
                primary,
                attempts = record.work.attempts,
                "proved native reaction expired before application"
            ),
        }
        return Ok(());
    }
    if now < record.work.next_retry_ms && !(publication_hint && record.work.state == State::Owed) {
        return Ok(());
    }
    if record.work.state == State::Owed {
        let Some((posted_ms, mark)) = prove(root, shared, port, &record.work, now, deadline).await
        else {
            if publication_hint {
                return Ok(());
            }
            record.work.retry(now, "whole run posting unconfirmed");
            return record.save().await.map(drop);
        };
        record.work.state = State::Proved {
            posted_ms,
            proved_ms: now,
            mark,
        };
        record.work.attempts = 0;
        record.work.next_retry_ms = now;
        record.work.last_error = None;
        record = record.save().await?;
    }
    let State::Proved { mark, .. } = record.work.state else {
        return Ok(());
    };
    let (channel, primary) = (record.work.channel, record.work.primary);
    let Some(http) = shared.serenity_http_or_token_fallback() else {
        return Err("unguarded reaction needs a Discord transport".into());
    };
    let (channel, primary) = (ChannelId::new(channel), MessageId::new(primary));
    let generation = record.work.generation;
    let applied = match mark {
        TurnViewTerminalMark::Completed => {
            turn_view_reconciler::note_intake_turn_completed(
                shared,
                &http,
                channel,
                primary,
                generation,
                "native_reaction_settle",
            )
            .await
        }
        TurnViewTerminalMark::Failed => {
            turn_view_reconciler::note_intake_turn_failed(
                shared,
                &http,
                channel,
                primary,
                generation,
                "native_reaction_settle",
            )
            .await
        }
    };
    let outcome = if applied {
        TurnViewTerminalOutcome::Applied
    } else {
        TurnViewTerminalOutcome::RetryableFailure
    };
    match outcome {
        TurnViewTerminalOutcome::RetryableFailure => record
            .work
            .retry(now, "guarded reaction application failed"),
        _ => {
            if outcome == TurnViewTerminalOutcome::ForeignAttempt {
                tracing::warn!(
                    ?channel,
                    ?primary,
                    "native reaction belongs to another turn execution"
                );
            }
            record.work.state = State::Done {
                at_ms: now,
                outcome,
            };
            record.work.last_error = None;
        }
    }
    record.save().await.map(drop)
}
