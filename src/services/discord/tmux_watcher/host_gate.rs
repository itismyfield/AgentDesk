//! Host gate for the watcher's destructive exits: a death, kill or clear acts only on a
//! session the host evidence, the channel's inflight row and sessions row included, leaves tmux.

use super::*;
use crate::services::discord::codex_absence::replacement::Probe as ReplacementProbe;
use crate::services::discord::host_liveness;
use crate::services::discord::host_teardown_gate::shared_teardown;
use crate::services::discord::inflight::{KeyedTeardown, load_inflight_state_read_only_result};
use crate::services::provider::session_probe::SessionLiveness;
use crate::services::session_host::HostPresence;

/// The channel's inflight row as evidence about `name`; a row naming another session is none.
fn channel_row(
    provider: &ProviderKind,
    channel_id: ChannelId,
    name: &str,
) -> Result<Option<InflightTurnState>, String> {
    let row = load_inflight_state_read_only_result(provider, channel_id.get())?;
    Ok(row.filter(|row| row.tmux_session_name.as_deref().is_none_or(|n| n == name)))
}

/// The watcher's liveness probe with the host the channel's row records; an unread row keeps it.
pub(in crate::services::discord::tmux::tmux_watcher) async fn tmux_alive(
    shared: &SharedData,
    name: &str,
    channel_id: ChannelId,
    host: &HostSnapshot,
) -> bool {
    let probe = row_probe(shared, name, channel_id);
    host_alive(shared, name, channel_id, host, probe).await
}

/// [`tmux_alive`] for the watcher's poll and idle-read death probes.
pub(in crate::services::discord::tmux::tmux_watcher) async fn tmux_alive_for_watcher(
    shared: &SharedData,
    name: &str,
    channel_id: ChannelId,
    host: &HostSnapshot,
) -> bool {
    #[cfg(any(test, feature = "test-support"))]
    crate::services::discord::inflight::o_seed_observation::record_event(
        &watcher_provider(shared, name).await,
        channel_id.get(),
        "host_probe",
    );
    tmux_alive(shared, name, channel_id, host).await
}

async fn row_probe(shared: &SharedData, name: &str, channel_id: ChannelId) -> bool {
    match channel_row(&watcher_provider(shared, name).await, channel_id, name) {
        Ok(row) => probe_tmux_session_liveness_with_row(name, row).await,
        Err(error) => {
            tracing::info!(
                name,
                error,
                "watcher kept the session: inflight row unreadable"
            );
            true
        }
    }
}

/// [`host_alive`] on the marker-only probe of a session the watcher holds no row for.
pub(in crate::services::discord::tmux::tmux_watcher) async fn marker_alive(
    shared: &SharedData,
    name: &str,
    channel_id: ChannelId,
    host: &HostSnapshot,
) -> bool {
    let probe = probe_tmux_session_liveness(name);
    host_alive(shared, name, channel_id, host, probe).await
}

pub(in crate::services::discord::tmux::tmux_watcher) async fn background_agent_pending(
    provider: &ProviderKind,
    host: &HostSnapshot,
    name: Option<String>,
) -> bool {
    let pane_readable = name
        .as_deref()
        .is_none_or(|n| host.refresh_sync(n) != WatchHost::Herdr);
    let sniff = crate::services::discord::tmux::sniff_background_agent_pending_for_completion;
    sniff(provider, name.as_deref(), pane_readable).await
}

/// `probe` decides only off Herdr, which is never probed as tmux; a death it reports stands
/// unless a re-read of an unverified sessions row names Herdr.
pub async fn host_alive(
    shared: &SharedData,
    name: &str,
    channel_id: ChannelId,
    host: &HostSnapshot,
    probe: impl std::future::Future<Output = bool>,
) -> bool {
    if host.refresh_sync(name) == WatchHost::Herdr {
        tracing::debug!(name, "watcher kept the session: host is Herdr");
        return true;
    }
    let provider = watcher_provider(shared, name).await;
    let replacement =
        (provider == ProviderKind::Codex).then(|| ReplacementProbe::new(channel_id.get(), name));
    if replacement
        .as_ref()
        .is_some_and(ReplacementProbe::defer_death)
        || probe.await
    {
        return true;
    }
    let stands = host
        .death_stands(shared, &provider, channel_id.get(), name)
        .await;
    if !stands {
        tracing::info!(
            name,
            "watcher kept the session: its sessions row names Herdr"
        );
    }
    !stands
        || replacement
            .as_ref()
            .is_some_and(ReplacementProbe::defer_death)
}

/// The provider the watcher keys its own inflight reads by.
pub(in crate::services::discord::tmux::tmux_watcher) async fn watcher_provider(
    shared: &SharedData,
    name: &str,
) -> ProviderKind {
    match parse_provider_and_channel_from_tmux_name(name) {
        Some((provider, _)) => provider,
        None => shared.settings.read().await.provider.clone(),
    }
}

/// The keyed host verdict before the watcher kills or clears `name`; `false` keeps it. A missing
/// sessions row goes on: a session reacquired at restart never ran the best-effort row write.
pub(in crate::services::discord::tmux::tmux_watcher) async fn admits_teardown(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    name: &str,
    action: &str,
) -> bool {
    match shared_teardown(shared, provider, channel_id.get(), name, None, action).await {
        KeyedTeardown::Cleared(_) | KeyedTeardown::RowMissing => true,
        KeyedTeardown::Kept => false,
    }
}

/// [`admits_teardown`] for a kill the watcher starts on its own; a Herdr-configured channel's
/// session is kept whatever its rows say.
pub(in crate::services::discord::tmux::tmux_watcher) async fn admits_automatic_kill(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    name: &str,
    action: &str,
) -> bool {
    let configured = crate::services::discord::host_defer_gate::configured_refusal;
    configured(shared, provider, channel_id.get())
        .await
        .is_none()
        && admits_teardown(shared, provider, channel_id, name, action).await
}

/// A pane tmux confirms dead, or an unanswered probe the wrapper's `.pane_dead` confirms.
/// Herdr is never dead here; the keyed teardown gate before it already read the sessions row.
pub(in crate::services::discord::tmux::tmux_watcher) fn tmux_pane_dead(
    provider: &ProviderKind,
    channel_id: ChannelId,
    name: &str,
    host: &HostSnapshot,
) -> bool {
    if host.refresh_sync(name) == WatchHost::Herdr {
        return false;
    }
    let Ok(row) = channel_row(provider, channel_id, name) else {
        return false;
    };
    match host_liveness::observe_liveness(name, row.as_ref()) {
        SessionLiveness::Missing => true,
        SessionLiveness::ProbeFailed if tmux_dead_marker_exists(name) => true,
        SessionLiveness::ProbeFailed => {
            tracing::info!(
                name,
                "watcher kept the pane: the tmux probe went unanswered"
            );
            false
        }
        SessionLiveness::Alive | SessionLiveness::Unknown => false,
    }
}

/// A session tmux confirms present whose panes read dead by [`tmux_pane_dead`].
pub(in crate::services::discord::tmux::tmux_watcher) fn tmux_dead_pane_present(
    provider: &ProviderKind,
    channel_id: ChannelId,
    name: &str,
    host: &HostSnapshot,
) -> bool {
    if host.refresh_sync(name) == WatchHost::Herdr {
        return false;
    }
    let Ok(row) = channel_row(provider, channel_id, name) else {
        return false;
    };
    host_liveness::observe_presence(name, row.as_ref()) == Some(HostPresence::Present)
        && tmux_pane_dead(provider, channel_id, name, host)
}
