//! A Herdr channel's own admitted Bound execution, found before any watcher claims it.
use super::*;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{HostedLookupKey, load_hosted_execution_pg};
use crate::services::discord::SharedData;
use crate::services::session_host::thread_host::{
    ReattachRoute, reattach_route, reattach_route_is_current,
};
use poise::serenity_prelude::ChannelId;

/// The logical session of this node's Bound Herdr execution on `channel` once a reconcile admitted
/// it, judged as a claimed watcher would be; `None` leaves the channel to the Unbound read.
pub async fn admitted(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Option<String> {
    read_admitted(shared, provider, channel)
        .await
        .map(|(name, _, _)| name)
}

pub(super) async fn read_admitted(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Option<(String, HostedObservation, ReattachRoute)> {
    let id = channel.get();
    let route = reattach_route(id)?;
    let pool = shared.pg_pool.as_ref()?;
    let channel_text = channel.to_string();
    let key = canonical_key(shared, provider, &channel_text);
    let HostedLookup::Found(found) = load_hosted_execution_pg(pool, key).await else {
        return None;
    };
    reattach_route_is_current(id, provider, &route).then_some(())?;
    let name = admitted_at(shared, provider, channel, &found, &route.endpoint)?;
    Some((name, found, route))
}

pub(super) fn canonical_key<'a>(
    shared: &'a SharedData,
    provider: &'a ProviderKind,
    channel_id: &'a str,
) -> HostedLookupKey<'a> {
    HostedLookupKey::Canonical {
        provider: provider.as_str(),
        identity: CanonicalSessionIdentity {
            kind: SessionIdentityKind::DiscordChannel,
            discord_token_hash: &shared.token_hash,
            channel_id,
        },
    }
}

pub(super) fn admitted_at(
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
