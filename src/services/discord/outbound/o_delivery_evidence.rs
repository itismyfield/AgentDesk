//! Exact message readback over the union of local Posted and existing shared receipts.

use super::o_delivery_manifest::Manifest;
use crate::services::tui_o::shadow::{IDENTITY_VERSION, UnitKey};
use crate::services::tui_o::{
    repost::{o_piece_delivery::PieceKey, projection::delivery_candidates},
    store::{delivery_evidence, ledger::PieceOutcome},
    writer::{DiscordPort, confirm},
};
use futures::StreamExt;
use poise::serenity_prelude::MessageId;
use std::{collections::HashSet, path::Path};
use tokio::time::Instant;

const V8_MANIFEST_VERSION: u32 = 8;

pub(super) struct EpisodeCovered {
    pub posted_ms: u64,
}

async fn verify<P: DiscordPort>(
    pool: Option<&sqlx::PgPool>,
    port: &P,
    plan: &Manifest,
    sent: usize,
    deadline: Instant,
    local: Option<&delivery_evidence::LocalEvidence>,
) -> Option<u64> {
    if !(V8_MANIFEST_VERSION..=IDENTITY_VERSION).contains(&plan.version)
        || !plan.body.is_char_boundary(sent)
        || sent >= plan.body.len()
    {
        return None;
    }
    let channel = plan.pieces.first()?.key.channel_id;

    let required: Vec<_> = plan
        .pieces
        .iter()
        .filter(|piece| piece.body_end > sent)
        .cloned()
        .collect();
    let checks = required.into_iter().map(|piece| async move {
        let recorded = local.and_then(|local| local.latest_piece(&piece.key, piece.index));
        let payload = piece.payload.as_str();
        if let Some(local) = local
            && let Some((_, record)) = recorded
            && record.payload == payload
            && let Some(PieceOutcome::Posted(id)) = record.outcome
        {
            if local.confirmed_post(&piece.key, piece.index, port.bot_id()) == Some(id) {
                return u64::try_from(MessageId::new(id).created_at().timestamp_millis()).ok();
            }
            if let Some(time) = exact(port, channel, id, payload, deadline).await {
                return Some(time);
            }
        }
        let pool = pool?;
        let key = PieceKey::new(piece.key.clone(), piece.index)?;
        let mut ids = tokio::time::timeout_at(
            deadline,
            delivery_candidates(pool, &key, port.bot_id(), payload),
        )
        .await
        .ok()?
        .ok()?;
        ids.sort_unstable();
        ids.dedup();
        for id in ids {
            if Instant::now() >= deadline {
                return None;
            }
            if let Some(time) = exact(port, channel, id, payload, deadline).await {
                return Some(time);
            }
        }
        None
    });
    futures::stream::iter(checks)
        .buffer_unordered(8)
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<Option<Vec<_>>>()?
        .into_iter()
        .max()
}

async fn exact<P: DiscordPort>(
    port: &P,
    channel: u64,
    id: u64,
    payload: &str,
    deadline: Instant,
) -> Option<u64> {
    if id == 0 {
        return None;
    }
    let message = tokio::time::timeout_at(deadline, confirm::bounded(port.message(channel, id)))
        .await
        .ok()?
        .ok()??;
    if message.id != id
        || message.author_id != port.bot_id()
        || confirm::echo_text(&message.content) != confirm::echo_text(payload)
    {
        return None;
    }
    u64::try_from(MessageId::new(id).created_at().timestamp_millis()).ok()
}

pub(super) async fn episode<P: DiscordPort>(
    root: &Path,
    pool: Option<&sqlx::PgPool>,
    port: &P,
    plan: &Manifest,
    deadline: Instant,
) -> Option<EpisodeCovered> {
    if !plan.completed || plan.input.is_none() {
        return None;
    }
    let local = tokio::time::timeout_at(
        deadline,
        local_snapshot(
            root.to_path_buf(),
            plan.pieces.first()?.key.channel_id,
            local_keys(plan),
            deadline,
        ),
    )
    .await
    .ok()
    .flatten()?;
    verify(pool, port, plan, 0, deadline, local.as_ref())
        .await
        .map(|posted_ms| EpisodeCovered { posted_ms })
}

fn local_keys(plan: &Manifest) -> Vec<(UnitKey, u32)> {
    let mut seen = HashSet::new();
    plan.pieces
        .iter()
        .filter(|piece| seen.insert((&piece.key, piece.index)))
        .map(|piece| (piece.key.clone(), piece.index))
        .collect()
}

async fn local_snapshot(
    root: std::path::PathBuf,
    channel: u64,
    requested: Vec<(UnitKey, u32)>,
    deadline: Instant,
) -> Option<Option<delivery_evidence::LocalEvidence>> {
    if requested.len() > delivery_evidence::MAX_REQUESTED_KEYS {
        return Some(None);
    }
    tokio::task::spawn_blocking(move || {
        delivery_evidence::local(&root, channel, &requested, deadline)
    })
    .await
    .ok()
}

#[cfg(any(test, feature = "test-support"))]
#[path = "o_delivery_evidence_tests.rs"]
pub mod tests;
