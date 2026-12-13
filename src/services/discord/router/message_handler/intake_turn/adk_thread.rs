use super::*;
use crate::services::discord::adk_session;

pub(super) fn resolve_channel_id(
    adk_session_name: Option<&str>,
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
) -> Option<u64> {
    adk_session_name
        .and_then(adk_session::parse_thread_channel_id_from_name)
        .or_else(|| {
            shared
                .dispatch
                .thread_parents
                .contains_key(&channel_id)
                .then_some(channel_id.get())
        })
}

/// Where a turn runs and the routing it owns. Nothing is written until its mailbox claim
/// succeeds, so a turn that has not claimed cannot be taken for the channel's owner.
pub(super) type Route = crate::services::turn_orchestrator::QueuedRoute;

/// The thread edge that points at `target` as read at resolve time.
fn parent_of(shared: &SharedData, target: ChannelId) -> Option<ChannelId> {
    (shared.dispatch.thread_parents.iter())
        .filter(|edge| *edge.value() == target)
        .map(|edge| *edge.key())
        .min()
}

/// No routing decision: the channel's override as read at resolve time.
fn inherited_role(shared: &SharedData, target: ChannelId) -> Option<ChannelId> {
    shared.dispatch.role_overrides.get(&target).map(|v| *v)
}

/// Runs right after the claim: this turn's parent edge and override replace the channel's.
/// A replaced parent loses its thread guard, so its queue is kicked like any edge release.
pub(super) fn publish(route: &Route, shared: &Arc<SharedData>, provider: &ProviderKind) {
    let mut replaced = Vec::new();
    shared.dispatch.thread_parents.retain(|parent, thread| {
        let remove = *thread == route.target && Some(*parent) != route.parent;
        if remove {
            replaced.push(*parent);
        }
        !remove
    });
    if let Some(parent) = route.parent {
        shared.dispatch.thread_parents.insert(parent, route.target);
    }
    use crate::services::discord::turn_finalizer::cleanup;
    cleanup::kickoff_thread_parents_after_finalize(shared, provider, replaced);
    match route.role {
        Some(role) => _ = shared.dispatch.role_overrides.insert(route.target, role),
        None => _ = shared.dispatch.role_overrides.remove(&route.target),
    }
}

pub(super) fn resolve(shared: &SharedData, channel_id: ChannelId, queued: Option<Route>) -> Route {
    // A replayed item keeps the route it resolved before it lost its claim.
    match queued {
        Some(queued) if queued.target == channel_id => queued,
        _ => Route {
            target: channel_id,
            parent: parent_of(shared, channel_id),
            role: inherited_role(shared, channel_id),
        },
    }
}
