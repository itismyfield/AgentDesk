use super::HealthRegistry;
use super::health_port::AxisBSite;
#[cfg(unix)]
use crate::services::provider::ProviderKind;

#[cfg(not(unix))]
pub(super) async fn automatic_stale_sweep_warrants(
    _registry: &HealthRegistry,
    _session_key: &str,
    _provider_name: &str,
    _: Option<&str>,
    site: AxisBSite,
) -> bool {
    site.is_stale_sweep()
}

#[cfg(unix)]
pub(super) async fn automatic_stale_sweep_warrants(
    registry: &HealthRegistry,
    session_key: &str,
    provider_name: &str,
    channel_id: Option<&str>,
    site: AxisBSite,
) -> bool {
    if !site.is_stale_sweep() {
        return false;
    }
    let Some(identity) =
        crate::services::discord::session_identity::SessionIdentity::parse(session_key)
    else {
        return true;
    };
    let Some(provider) = ProviderKind::from_str(provider_name) else {
        return true;
    };
    let Some((identity_provider, _)) = identity.provider_and_channel() else {
        return true;
    };
    let Some(channel_id) = channel_id
        .and_then(|id| id.parse::<u64>().ok())
        .filter(|id| *id != 0)
    else {
        return false;
    };
    if crate::services::tui_o::cutover::owns_output(channel_id) {
        return false;
    }
    if identity_provider != provider {
        return true;
    }
    let Some(snapshot) = registry
        .snapshot_watcher_state_for_provider(&provider, channel_id)
        .await
    else {
        return true;
    };
    let Some((verdict, _)) = snapshot.reachability_observation() else {
        return true;
    };
    use super::reachability::verdict::ReachabilityVerdict::*;
    match verdict {
        Reachable => true,
        TransportUnknown { .. } => false,
        Degraded { .. } | Unreachable { .. } | Unknown { .. } | Expired { .. } => {
            snapshot.mailbox_active_turn_nonce.is_none()
        }
    }
}
