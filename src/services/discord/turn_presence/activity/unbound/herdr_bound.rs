//! A Herdr channel's own admitted Bound execution, found before any watcher claims it.
use super::*;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{HostedLookupKey, load_hosted_execution_pg};
use crate::services::discord::SharedData;
use poise::serenity_prelude::ChannelId;
use std::sync::Arc;

/// The logical session of this node's Bound Herdr execution on `channel` once a reconcile admitted
/// it, judged as a claimed watcher would be; `None` leaves the channel to the Unbound read.
pub async fn admitted(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Option<String> {
    admitted_with_quiet(shared, provider, channel, None).await
}

use super::super::lock;
use super::live::{
    Quiet,
    publication::{UnboundDbDigest, channel_digest_unchanged, query_index},
};
use tokio::time::Instant;
pub(super) struct HerdrStamp {
    pub(super) at: Instant,
    generation: u64,
    found: HostedObservation,
    route: crate::services::session_host::thread_host::ReattachRoute,
    digest: UnboundDbDigest,
}

pub(in super::super) async fn admitted_with_quiet(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    quiet: Option<(&Quiet, Instant)>,
) -> Option<String> {
    use crate::services::session_host::thread_host::{reattach_route, reattach_route_is_current};
    let id = channel.get();
    let old = quiet.and_then(|(q, _)| lock(&q.herdr).remove(&id));
    let route = reattach_route(id)?;
    let pool = shared.pg_pool.as_ref()?;

    if let Some((q, now)) = quiet
        && let Some(wake) = &q.wake
        && let Some(mut stamp) = old.filter(|s| s.route == route)
    {
        let (keys, expected) = &stamp.digest;
        let sample = if wake.is_fresh(stamp.generation, stamp.at, now) {
            Some((stamp.at, stamp.generation))
        } else {
            channel_digest_unchanged(pool, wake, now, keys, expected).await
        };
        if let Some((at, generation)) = sample
            && reattach_route_is_current(id, provider, &route)
        {
            let name = admitted_at(shared, provider, channel, &stamp.found, &route.endpoint)?;
            stamp.at = at;
            stamp.generation = generation;
            lock(&q.herdr).insert(id, stamp);
            return Some(name);
        }
    }
    let token_hash = &shared.token_hash;
    let channel_text = channel.to_string();
    let identity = CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: token_hash,
        channel_id: &channel_text,
    };
    let key = HostedLookupKey::Canonical {
        provider: provider.as_str(),
        identity,
    };
    let generation = quiet.map_or(0, |(q, _)| q.generation());
    let HostedLookup::Found(found) = load_hosted_execution_pg(pool, key).await else {
        return None;
    };
    reattach_route_is_current(id, provider, &route).then_some(())?;
    let name = admitted_at(shared, provider, channel, &found, &route.endpoint)?;
    let keys = vec![channel_text];
    if let Some((q, at)) = quiet
        && let Ok(index) = query_index(pool, Some(&keys)).await
        && generation == q.generation()
    {
        let digest = (keys, index);
        let stamp = HerdrStamp {
            at,
            generation,
            found,
            route,
            digest,
        };
        lock(&q.herdr).insert(id, stamp);
    }
    Some(name)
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
