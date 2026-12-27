use std::collections::HashMap;

use poise::serenity_prelude::ChannelId;

use crate::services::discord::SharedData;
use crate::services::discord::relay_health::CoordFrontierObservation;
use crate::services::discord::turn_presence::activity::{admitted_session, admitted_sessions};
use crate::services::provider::ProviderKind;
pub(super) const WATCHER_STATE_DESYNC_STALE_MS: i64 = 30_000;

#[derive(Debug)]
pub(super) struct SessionEnrichment {
    pub attached: bool,
    pub watcher_attached_stale: bool,
    pub watcher_owner_channel_id: Option<u64>,
    pub watcher_output_path: Option<String>,
    pub tmux_session: Option<String>,
    pub last_relay_offset: u64,
    pub last_relay_ts_ms: i64,
    pub reconnect_count: u64,
    pub last_capture_offset: Option<u64>,
    pub unread_bytes: Option<u64>,
    pub desynced: bool,
    pub coord_observation: CoordFrontierObservation,
}

impl SessionEnrichment {
    pub async fn load(
        shared: &SharedData,
        provider: Option<&ProviderKind>,
        channel: ChannelId,
    ) -> Self {
        let tmux_session = match provider {
            Some(provider) => admitted_session(shared, provider, channel).await,
            None => None,
        };
        Self::observe(shared, channel, tmux_session).await
    }

    pub async fn load_all(
        shared: &SharedData,
        provider: Option<&ProviderKind>,
        channels: &[ChannelId],
    ) -> Vec<Self> {
        let sessions = match provider {
            Some(provider) => admitted_sessions(shared, provider, channels).await,
            None => HashMap::new(),
        };
        let mut loaded = Vec::with_capacity(channels.len());
        for channel in channels {
            let tmux_session = sessions.get(channel).cloned();
            loaded.push(Self::observe(shared, *channel, tmux_session).await);
        }
        loaded
    }

    async fn observe(
        shared: &SharedData,
        channel: ChannelId,
        tmux_session: Option<String>,
    ) -> Self {
        use std::sync::atomic::Ordering::Acquire;
        let watcher_output_path = tmux_session.as_deref().and_then(|name| {
            (crate::services::tui_prompt_dedupe::owner_channel_for_tmux_session(name)
                == Some(channel.get()))
            .then(|| crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(name))
            .flatten()
            .map(|binding| binding.output_path)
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
            attached: tmux_session.is_some(),
            watcher_owner_channel_id: tmux_session.as_ref().map(|_| channel.get()),
            watcher_attached_stale: false,
            watcher_output_path,
            tmux_session,
            last_relay_offset,
            last_relay_ts_ms,
            reconnect_count,
            last_capture_offset,
            unread_bytes,
            desynced,
            coord_observation,
        }
    }
}
