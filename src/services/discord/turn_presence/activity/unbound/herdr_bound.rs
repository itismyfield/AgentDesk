//! A Herdr channel's own admitted Bound execution, found before any watcher claims it.
use super::*;
use crate::services::discord::SharedData;
use poise::serenity_prelude::ChannelId;

pub(in crate::services::discord::turn_presence::activity) fn admitted_at(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    found: &HostedObservation,
    endpoint: &ChannelEndpoint,
) -> Option<String> {
    let HostedRecord::Known(record) = &found.record else {
        return None;
    };
    let owner = &record.owner;
    let local = local_owner(
        owner,
        provider,
        channel.get(),
        &shared.token_hash,
        &owner.logical_key,
        crate::config::session_hosts::local_node().as_deref(),
    );
    let ok = local
        && owner.owner_node == endpoint.execution_node
        && crate::config::runtime_root()
            .is_some_and(|root| root.to_string_lossy() == owner.runtime_root)
        && herdr_record_at(found, HostedState::Bound, owner, endpoint)
        && crate::services::discord::recovery_engine::herdr_reader::admission(
            channel.get(),
            record,
        )
        .is_some();
    ok.then(|| owner.logical_key.clone())
}
