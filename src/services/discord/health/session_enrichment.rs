use poise::serenity_prelude::ChannelId;

use crate::services::discord::SharedData;
use crate::services::discord::host_liveness;
use crate::services::discord::relay_health::CoordFrontierObservation;
use crate::services::provider::ProviderKind;
use crate::services::provider::session_probe::SessionLiveness;
pub(super) const WATCHER_STATE_DESYNC_STALE_MS: i64 = 30_000;

/// Evidence about an execution owner used by the reachability ledger.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum ExecutorWitness {
    Present,
    Absent,
    Unwitnessed,
}

/// #5071 relay-tail S1 (I-4): one channel's relay coordinate, read once.

pub(super) fn observe_coord_frontier(
    shared: &SharedData,
    channel: ChannelId,
) -> CoordFrontierObservation {
    CoordFrontierObservation::observe(shared.tmux_relay_coords.get(&channel).map(|coord| {
        coord
            .confirmed_end_offset
            .load(std::sync::atomic::Ordering::Acquire)
    }))
}

#[derive(Debug)]
pub(super) struct SessionEnrichment {
    pub attached: bool,
    pub watcher_attached_stale: bool,
    pub watcher_owner_channel_id: Option<u64>,
    pub watcher_output_path: Option<String>,
    pub tmux_session: Option<String>,
    pub bridge_active: bool,
    pub last_relay_offset: u64,
    pub last_relay_ts_ms: i64,
    pub reconnect_count: u64,
    pub last_capture_offset: Option<u64>,
    pub unread_bytes: Option<u64>,
    pub tail_observation: super::TailObservation,
    pub desynced: bool,
    pub coord_observation: CoordFrontierObservation,
}

impl SessionEnrichment {
    pub async fn load(
        shared: &SharedData,
        provider: Option<&ProviderKind>,
        channel: ChannelId,
    ) -> Self {
        use std::sync::atomic::Ordering::Acquire;
        let binding = shared.tmux_watchers.channel_binding(&channel);
        let watcher_output_path = binding.as_ref().and_then(|item| item.output_path.clone());
        let tmux_session = binding.as_ref().map(|item| item.tmux_session_name.clone());
        let watcher_attached_stale = tmux_session
            .as_deref()
            .is_some_and(|name| shared.tmux_watchers.tmux_session_is_stale(name) == Some(true));
        let bridge_active = !crate::services::tui_o::cutover::owns_output(channel.get())
            && provider.is_some_and(|provider| {
                super::super::live_bridge::is_live(provider, channel.get())
            });
        let coord = shared.tmux_relay_coords.get(&channel).map(|entry| {
            (
                entry.confirmed_end_offset.load(Acquire),
                entry.last_relay_ts_ms.load(Acquire),
                entry.reconnect_count.load(Acquire),
            )
        });
        let coord_observation = CoordFrontierObservation::observe(coord.map(|entry| entry.0));
        let (last_relay_offset, last_relay_ts_ms, reconnect_count) = coord.unwrap_or_default();
        let last_capture_offset = match watcher_output_path.as_deref() {
            Some(path) => tokio::fs::metadata(path)
                .await
                .ok()
                .filter(|m| m.is_file())
                .map(|m| m.len()),
            None => None,
        };
        let unread_bytes = last_capture_offset.map(|end| end.saturating_sub(last_relay_offset));
        let desynced = last_relay_ts_ms > 0
            && chrono::Utc::now()
                .timestamp_millis()
                .saturating_sub(last_relay_ts_ms)
                >= WATCHER_STATE_DESYNC_STALE_MS
            && unread_bytes.is_some_and(|n| n > 0);
        Self {
            attached: binding.is_some(),
            watcher_owner_channel_id: binding.map(|item| item.owner_channel_id.get()),
            watcher_attached_stale,
            watcher_output_path,
            tmux_session,
            bridge_active,
            last_relay_offset,
            last_relay_ts_ms,
            reconnect_count,
            last_capture_offset,
            unread_bytes,
            tail_observation: Default::default(),
            desynced,
            coord_observation,
        }
    }

    pub async fn probe_tmux_session_alive(tmux_session: Option<&str>) -> Option<bool> {
        match tmux_session {
            Some(name) => {
                let probe_target = name.to_string();
                let liveness = tokio::task::spawn_blocking(move || {
                    host_liveness::observe_liveness(&probe_target, None)
                })
                .await
                .ok()?;
                liveness_as_alive(liveness)
            }
            None => None,
        }
    }
}

fn liveness_as_alive(liveness: SessionLiveness) -> Option<bool> {
    match liveness {
        SessionLiveness::Alive => Some(true),
        SessionLiveness::Missing => Some(false),
        SessionLiveness::ProbeFailed | SessionLiveness::Unknown => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::discord;
    #[tokio::test]
    async fn the_health_poll_reports_an_absent_coordinate_as_absent() {
        let shared = discord::make_shared_data_for_tests();
        let channel = ChannelId::new(5_071_000_000_000_043);

        let missed = SessionEnrichment::load(&shared, None, channel).await;
        assert_eq!(
            missed.coord_observation,
            CoordFrontierObservation::Absent,
            "a channel with no coordinate entry must poll as Absent, not as a zero frontier"
        );
        assert_eq!(
            missed.last_relay_offset, 0,
            "the tuple's unwrap_or zero is unchanged — S2 owns making it unknown"
        );
        assert!(
            !shared.tmux_relay_coords.contains_key(&channel),
            "the poll must not create the entry it failed to find"
        );

        let coord = std::sync::Arc::new(discord::TmuxRelayCoord::new(channel));
        shared.tmux_relay_coords.insert(channel, coord);
        let present = SessionEnrichment::load(&shared, None, channel).await;
        assert_eq!(
            present.coord_observation,
            CoordFrontierObservation::PresentZero,
            "an entry that never advanced is a different fact from no entry"
        );
        assert_eq!(
            present.last_relay_offset, missed.last_relay_offset,
            "both readings still produce the same frontier — only the provenance separates them"
        );
    }
}
