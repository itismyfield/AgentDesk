use super::{ChannelId, ProviderKind, SharedData};
use crate::services::session_host::surface_policy::uses_relay;
#[cfg(unix)]
use crate::services::tui_o::store::agy_spool::AgyTarget;
use crate::services::{
    discord::agy_delivery::idle_scan_complete,
    tui_o::{
        cutover::{self, intake_route::relay_gate},
        ownership::{GatewayOwnership, OwnershipGate},
    },
};
use std::{
    num::NonZeroU64,
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
};

#[derive(Clone)]
pub(super) struct ReadyChannel {
    pub(super) root: PathBuf,
    pub(super) gate: Arc<OwnershipGate>,
    pub(super) epoch: NonZeroU64,
    #[cfg(unix)]
    pub(super) target: AgyTarget,
}

pub(super) fn selected(provider: &ProviderKind, channel: ChannelId) -> bool {
    let enabled = &crate::services::agy_acp::ENABLED;
    (*provider != ProviderKind::Antigravity || enabled.load(Ordering::Relaxed))
        && uses_relay(provider, channel.get())
}

pub(super) fn ready_channel(
    shared: &SharedData,
    provider: &ProviderKind,
    destination: ChannelId,
    observe: impl FnOnce(&OwnershipGate) -> Option<GatewayOwnership>,
) -> Result<ReadyChannel, &'static str> {
    if !selected(provider, destination) || shared.provider != *provider {
        return Err("ACP recorded input is not selected");
    }
    if shared.pg_pool.is_none() {
        return Err("ACP database pool is unavailable");
    }
    if !shared
        .restart
        .reconcile_done
        .load(std::sync::atomic::Ordering::Acquire)
    {
        return Err("ACP restart reconciliation is pending");
    }
    let channel = destination.get();
    let (_target, gate) = cutover::with_boot_channels(|boot| {
        let gate = relay_gate(boot?, provider.as_str(), channel);
        Some((boot?.relay_target(channel)?, gate))
    })
    .ok_or("ACP writer target is unavailable")?;
    #[cfg(unix)]
    crate::services::turn_host::recorded_endpoint(destination.get(), _target.logical_channel())
        .ok_or("ACP recorded endpoint is unavailable")?;
    let root = crate::config::runtime_root().ok_or("ACP runtime root is unavailable")?;
    if !idle_scan_complete(&root) {
        return Err("ACP initial custody scan is pending");
    }
    let gate = gate.ok_or("ACP writer ownership is unconfirmed")?;
    let epoch = observe(&gate)
        .and_then(GatewayOwnership::epoch)
        .and_then(NonZeroU64::new)
        .ok_or("ACP writer ownership is unconfirmed")?;
    Ok(ReadyChannel {
        root,
        gate,
        epoch,
        #[cfg(unix)]
        target: _target,
    })
}
