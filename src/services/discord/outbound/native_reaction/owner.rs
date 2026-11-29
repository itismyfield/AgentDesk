//! Determine custody for a named inflight turn across the native cleanup handoff.

use super::store;
use crate::services::{
    discord::{
        SharedData, inflight::InflightTurnState, runtime_store, turn_finalizer::native_prepare,
    },
    provider::ProviderKind,
    tui_input::human_frame::history::v2::Registry,
};
use std::{future::Future, path::Path};

#[expect(dead_code)]
pub(in crate::services::discord) async fn owns(
    shared: &SharedData,
    row: &InflightTurnState,
) -> bool {
    if row.provider != ProviderKind::Claude.as_str() || row.turn_nonce.is_none() {
        return false;
    }
    let inspect = async {
        let root = runtime_store::agentdesk_root().ok_or("native reaction runtime unavailable")?;
        let registry = Registry::runtime()?;
        owns_row(
            &root,
            &registry,
            row,
            native_prepare::holds_row(shared, row),
        )
        .await
    };
    match inspect.await {
        Ok(owns) => owns,
        Err(error) => {
            tracing::warn!(channel_id = row.channel_id, user_msg_id = row.user_msg_id, %error, "native reaction custody undecidable");
            true
        }
    }
}

pub(super) async fn owns_row(
    root: &Path,
    registry: &Registry,
    row: &InflightTurnState,
    holds: impl Future<Output = bool>,
) -> Result<bool, String> {
    let Some(nonce) = row.turn_nonce.as_deref().filter(|nonce| !nonce.is_empty()) else {
        return Ok(false);
    };
    if row.provider != ProviderKind::Claude.as_str() {
        return Ok(false);
    }
    if holds.await {
        return Ok(true);
    }
    let (root, registry, nonce) = (root.to_path_buf(), registry.clone(), nonce.to_string());
    let (channel, primary) = (row.channel_id, row.user_msg_id);
    tokio::task::spawn_blocking(move || {
        if store::present(&store::path(&root, channel, primary, &nonce))? {
            return Ok(true);
        }
        let settled = registry.native_settlements(|settlement| {
            settlement.outcome.is_some()
                && settlement.ticket.channel_id == channel
                && settlement
                    .ticket
                    .owning_episode
                    .as_ref()
                    .is_some_and(|episode| {
                        episode.user_message_id == primary && episode.turn_nonce == nonce
                    })
        })?;
        drop(settled);
        Ok(false)
    })
    .await
    .map_err(|error| error.to_string())?
}
