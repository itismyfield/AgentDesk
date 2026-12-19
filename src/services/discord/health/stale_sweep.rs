use super::HealthRegistry;
use super::health_port::AxisBSite;
#[cfg(unix)]
use crate::services::provider::ProviderKind;

#[cfg(not(unix))]
pub(super) async fn automatic_stale_sweep_warrants(
    _registry: &HealthRegistry,
    _session_key: &str,
    _provider_name: &str,
    site: AxisBSite,
) -> bool {
    site.is_stale_sweep()
}

#[cfg(unix)]
pub(super) async fn automatic_stale_sweep_warrants(
    registry: &HealthRegistry,
    session_key: &str,
    provider_name: &str,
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
    let Some((identity_provider, channel)) = identity.provider_and_channel() else {
        return true;
    };
    let Ok(channel_id) = channel.parse::<u64>() else {
        return true;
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
    match stale_thread_rule(verdict) {
        WarrantRule::PassLedger => true,
        WarrantRule::RequireEpisode => {
            exact_episode_evidence(&provider, &snapshot) != EpisodeEvidence::Mismatched
        }
        WarrantRule::Deny => false,
    }
}

#[cfg(unix)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::services::discord) enum WarrantRule {
    PassLedger,
    RequireEpisode,
    Deny,
}

#[cfg(unix)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::services::discord) enum EpisodeEvidence {
    Matched,
    Mismatched,
    OperandAbsent,
}

#[cfg(unix)]
pub(in crate::services::discord) fn compare_episode_nonces(
    mailbox_nonce: Option<&str>,
    inflight_nonce: Option<&str>,
) -> EpisodeEvidence {
    let Some(mailbox_nonce) = mailbox_nonce.filter(|nonce| !nonce.is_empty()) else {
        return EpisodeEvidence::OperandAbsent;
    };
    let Some(inflight_nonce) = inflight_nonce.filter(|nonce| !nonce.is_empty()) else {
        return EpisodeEvidence::OperandAbsent;
    };
    if inflight_nonce == mailbox_nonce {
        EpisodeEvidence::Matched
    } else {
        EpisodeEvidence::Mismatched
    }
}

#[cfg(unix)]
pub(in crate::services::discord) fn exact_episode_evidence(
    provider: &ProviderKind,
    snapshot: &super::WatcherStateSnapshot,
) -> EpisodeEvidence {
    let inflight = crate::services::discord::inflight::load_inflight_state_read_only(
        provider,
        snapshot.relay_health.channel_id,
    );
    compare_episode_nonces(
        snapshot.mailbox_active_turn_nonce.as_deref(),
        inflight
            .as_ref()
            .and_then(|state| state.turn_nonce.as_deref()),
    )
}

#[cfg(unix)]
pub(in crate::services::discord) fn stale_thread_rule(
    verdict: &super::reachability::verdict::ReachabilityVerdict,
) -> WarrantRule {
    use super::reachability::verdict::ReachabilityVerdict::*;
    use WarrantRule::*;
    match verdict {
        Reachable => PassLedger,
        Degraded { .. } => RequireEpisode,
        TransportUnknown { .. } => Deny,
        Unreachable { .. } => RequireEpisode,
        Unknown { .. } => RequireEpisode,
        Expired { .. } => RequireEpisode,
    }
}
