use super::*;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookupKey, load_channel_hosted_executions_pg, load_hosted_execution_pg,
};
use crate::services::discord::SharedData;
use crate::services::discord::recovery_engine::session_reader::admission;
use crate::services::session_host::thread_host::{
    ReattachRoute, reattach_route, reattach_route_is_current,
};
use poise::serenity_prelude::ChannelId;
use std::collections::HashMap;

pub(in crate::services::discord::turn_presence::activity) struct View {
    pub record: Box<HostedExecution>,
    pub route: ReattachRoute,
}

pub(in crate::services::discord::turn_presence::activity) async fn read_view(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Option<(View, HostedObservation)> {
    let route = reattach_route(channel.get())?;
    let pool = shared.pg_pool.as_ref()?;
    let channel_text = channel.to_string();
    let key = canonical_key(shared, provider, &channel_text);
    let HostedLookup::Found(found) = load_hosted_execution_pg(pool, key).await else {
        return None;
    };
    let record = view_on(shared, provider, channel, &found, &route)?;
    Some((
        View {
            record: Box::new(record.clone()),
            route,
        },
        found,
    ))
}

pub(in crate::services::discord::turn_presence::activity) async fn read_admitted_names(
    shared: &SharedData,
    provider: &ProviderKind,
    channels: &[ChannelId],
) -> HashMap<ChannelId, String> {
    let Some(pool) = shared.pg_pool.as_ref() else {
        return HashMap::new();
    };
    let routes: Vec<_> = channels
        .iter()
        .filter_map(|channel| Some((*channel, reattach_route(channel.get())?)))
        .collect();
    let ids: Vec<u64> = routes.iter().map(|(channel, _)| channel.get()).collect();
    let hash = &shared.token_hash;
    let lookups = load_channel_hosted_executions_pg(pool, provider.as_str(), hash, &ids).await;
    let admitted = |(channel, route): (ChannelId, ReattachRoute)| {
        let Some(HostedLookup::Found(found)) = lookups.get(&channel.get()) else {
            return None;
        };
        let record = view_on(shared, provider, channel, found, &route)?;
        (record.state == HostedState::Bound).then(|| (channel, record.owner.logical_key.clone()))
    };
    routes.into_iter().filter_map(admitted).collect()
}

pub(super) fn view_on<'a>(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    found: &'a HostedObservation,
    route: &ReattachRoute,
) -> Option<&'a HostedExecution> {
    reattach_route_is_current(channel.get(), provider, route).then_some(())?;
    view_at(shared, provider, channel, found, &route.endpoint)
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

pub(super) fn view_at<'a>(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    found: &'a HostedObservation,
    endpoint: &ChannelEndpoint,
) -> Option<&'a HostedExecution> {
    let HostedRecord::Known(record) = &found.record else {
        return None;
    };
    let record = local_record_at(
        found,
        record.state,
        endpoint,
        provider,
        channel.get(),
        &shared.token_hash,
        crate::config::runtime_root().as_deref(),
    )?;
    match record.state {
        HostedState::Bound => admission(channel.get(), record).map(|_| record),
        HostedState::Pending => Some(record),
        HostedState::Retired => None,
    }
}
