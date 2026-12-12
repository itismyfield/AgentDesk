//! A Herdr channel's own admitted Bound execution, found before any watcher claims it.
use super::*;
use crate::services::discord::SharedData;
use poise::serenity_prelude::ChannelId;
use std::sync::Arc;

/// The logical session of this node's Bound Herdr execution on `channel` once a reconcile admitted
/// it, judged as a claimed watcher would be; `None` leaves the channel to the Unbound read.
pub(in crate::services::discord::turn_presence::activity) async fn admitted(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Option<String> {
    let endpoint =
        crate::services::session_host::thread_host::current_execution_cached(channel.get())
            .endpoint()?;
    let token_hash = &shared.token_hash;
    let pool = shared.pg_pool.as_ref()?;
    let HostedLookup::Found(found) = live::canonical(pool, provider, token_hash, channel).await
    else {
        return None;
    };
    let owner = admitted_owner(&found)?;
    let node = crate::config::session_hosts::local_node();
    let root = crate::config::runtime_root()?;
    let local = local_owner(
        owner,
        provider,
        channel.get(),
        token_hash,
        &owner.logical_key,
        node.as_deref(),
    );
    (local
        && owner.runtime_root == root.display().to_string()
        && herdr_record_at(&found, HostedState::Bound, owner, &endpoint))
    .then(|| owner.logical_key.clone())
}

pub(super) fn admitted_owner(found: &HostedObservation) -> Option<&HostedOwner> {
    let HostedRecord::Known(record) = &found.record else {
        return None;
    };
    let logical = &record.owner.logical_key;
    (record.state == HostedState::Bound
        && crate::services::tui_prompt_dedupe::herdr_claim_admission(logical, true).is_ok())
    .then_some(&record.owner)
}
