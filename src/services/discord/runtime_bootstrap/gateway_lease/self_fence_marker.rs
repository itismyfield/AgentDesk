use super::super::gateway_lease_recovery::{restart_file_nonce, try_create_restart_marker};
use crate::services::provider::ProviderKind;
use adk_failure_policy::{Failure, resolve};

#[derive(Clone, Copy, Debug)]
pub(in crate::services::discord::runtime_bootstrap) enum SelfFenceReason {
    PreferredYield,
    LeaseHeld,
    LeaseUnverified,
}

impl SelfFenceReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::PreferredYield => "gateway_preferred_yield",
            Self::LeaseHeld => "gateway_lease_held",
            Self::LeaseUnverified => "gateway_lease_unverified",
        }
    }
}

pub(in crate::services::discord::runtime_bootstrap) fn create_gateway_self_fence_restart_request(
    root: &std::path::Path,
    provider: &ProviderKind,
    nonce: &str,
    reason: SelfFenceReason,
) -> Result<bool, String> {
    let request = format!(
        "nonce={nonce}\nreason=gateway_lease_self_fence\nprovider={}\n",
        provider.as_str()
    );
    match try_create_restart_marker(root, nonce, &request) {
        Ok(true) => {
            tracing::info!(
                reason = %reason.as_str(),
                provider = %provider.as_str(),
                %nonce,
                "restart_pending published"
            );
            Ok(true)
        }
        Ok(false) if restart_file_nonce(root, "restart_pending").is_some() => Ok(false),
        Ok(false) => Err("existing restart marker has no valid nonce".to_string()),
        Err(error) => Err(error.to_string()),
    }
}

pub(super) fn missing_pool(provider: &ProviderKind) {
    resolve(Failure::IntegrityUnproved, |alarm| {
        tracing::error!(
            provider = provider.as_str(),
            ?alarm,
            "gateway lease recovery has no PG pool; fencing unproved transport"
        )
    });
}

pub(super) fn held_by_peer(provider: &ProviderKind) {
    let ts = chrono::Local::now().format("%H:%M:%S");
    resolve(Failure::IntegrityUnproved, |alarm| {
        tracing::error!(
            ?alarm,
            "  [{ts}] ⛔ GATEWAY-LEASE: {} singleton lease taken by another instance — self-fencing",
            provider.display_name()
        )
    });
}
