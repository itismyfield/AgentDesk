use super::*;
use crate::db::dispatched_sessions::hosted_execution::load_channel_hosted_executions_pg;
use crate::domain::ids::ChannelId;
use crate::services::chat::SharedData;
use crate::services::chat::recovery::session_reader::admission;
use crate::services::chat::session_canonical_identity::lookup_hosted;
use crate::services::session_host::thread_host::{
    ReattachRoute, reattach_route_for, reattach_route_is_current,
};
use std::collections::HashMap;

pub(in crate::services::chat::watch::activity) struct View {
    pub record: Box<HostedExecution>,
    pub route: ReattachRoute,
}

pub(in crate::services::chat::watch::activity) async fn read_view(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Option<(View, HostedObservation)> {
    let route = reattach_route_for(channel.get(), provider.as_str())?;
    let pool = shared.pg_pool.as_ref()?;
    let channel_text = channel.to_string();
    let HostedLookup::Found(found) =
        lookup_hosted(pool, &shared.token_hash, provider.as_str(), &channel_text).await
    else {
        return None;
    };
    let view = view_on(shared, provider, channel, &found, &route)?;
    Some((view, found))
}

pub(in crate::services::chat::watch::activity) async fn read_admitted_names(
    shared: &SharedData,
    provider: &ProviderKind,
    channels: &[ChannelId],
) -> HashMap<ChannelId, String> {
    let Some(pool) = shared.pg_pool.as_ref() else {
        return HashMap::new();
    };
    let routes: Vec<_> = channels
        .iter()
        .filter_map(|channel| {
            Some((
                *channel,
                reattach_route_for(channel.get(), provider.as_str())?,
            ))
        })
        .collect();
    let ids: Vec<u64> = routes.iter().map(|(channel, _)| channel.get()).collect();
    let hash = &shared.token_hash;
    let lookups = load_channel_hosted_executions_pg(pool, provider.as_str(), hash, &ids).await;
    let admitted = |(channel, route): (ChannelId, ReattachRoute)| {
        let Some(HostedLookup::Found(found)) = lookups.get(&channel.get()) else {
            return None;
        };
        let View { record, .. } = view_on(shared, provider, channel, found, &route)?;
        (record.state == HostedState::Bound).then_some((channel, record.owner.logical_key))
    };
    routes.into_iter().filter_map(admitted).collect()
}

pub(super) fn view_on(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    found: &HostedObservation,
    route: &ReattachRoute,
) -> Option<View> {
    reattach_route_is_current(channel.get(), provider, route).then_some(())?;
    let record = view_at(shared, provider, channel, found, &route.endpoint)?;
    Some(View {
        record: Box::new(record.clone()),
        route: route.clone(),
    })
}

pub(super) fn view_at<'a>(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    found: &'a HostedObservation,
    endpoint: &ChannelEndpoint,
) -> Option<&'a HostedExecution> {
    let record = local_record_at(
        found,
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
