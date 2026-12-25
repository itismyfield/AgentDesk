use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use poise::serenity_prelude::ChannelId;
use serde::Serialize;

use super::HealthStatus;
use crate::config;
use crate::services::{discord::session_runtime::known_thread_parent, tui_o::alarm};

#[derive(Debug, Default, Serialize)]
pub(super) struct E2eCells {
    #[serde(skip)]
    marked_channels: BTreeSet<u64>,
    alarms: Vec<CellAlarm>,
    gateway_only_channels: BTreeSet<u64>,
}

#[derive(Debug, Serialize)]
struct CellAlarm {
    kind: String,
    channel_id: u64,
}

impl E2eCells {
    pub(super) fn new() -> Self {
        let mut bindings = BTreeMap::new();
        if let Some(config) = config::snapshot() {
            for (_, channel) in config.agents.iter().flat_map(|agent| agent.channels.iter()) {
                let Some(id) = channel
                    .channel_id()
                    .and_then(|id| id.parse::<NonZeroU64>().ok())
                else {
                    continue;
                };
                let marked = channel.e2e_cell == Some(true);
                // A shared channel stays operational if any binding leaves it unmarked.
                bindings
                    .entry(id.get())
                    .and_modify(|cell| *cell &= marked)
                    .or_insert(marked);
            }
        }
        Self {
            marked_channels: bindings
                .into_iter()
                .filter_map(|(id, marked)| marked.then_some(id))
                .collect(),
            ..Self::default()
        }
    }

    pub(super) fn is_configured_cell(channel_id: u64) -> bool {
        channel_id != 0 && Self::new().contains(ChannelId::new(channel_id))
    }

    pub(super) fn is_empty(&self) -> bool {
        self.alarms.is_empty() && self.gateway_only_channels.is_empty()
    }

    pub(super) fn contains(&self, channel: ChannelId) -> bool {
        if self.marked_channels.is_empty() {
            return false;
        }
        // Both Discord parent checks populate this cache after confirming the thread kind.
        let id = known_thread_parent(channel).unwrap_or(channel.get());
        self.marked_channels.contains(&id)
    }

    pub(super) fn record_gateway_only(&mut self, id: u64) -> bool {
        if id != 0 && self.contains(ChannelId::new(id)) {
            self.gateway_only_channels.insert(id);
            return true;
        }
        false
    }

    pub(super) fn collect_alarms(
        &mut self,
        stalls: Vec<String>,
        status: &mut HealthStatus,
        reasons: &mut Vec<String>,
    ) {
        let alarms = alarm::health_reasons().into_iter().chain(stalls);
        self.collect_alarms_from(alarms, status, reasons);
    }

    fn collect_alarms_from(
        &mut self,
        alarms: impl IntoIterator<Item = String>,
        status: &mut HealthStatus,
        reasons: &mut Vec<String>,
    ) {
        for reason in alarms {
            if let Some(alarm) = self.cell_alarm(&reason) {
                self.alarms.push(alarm);
            } else {
                *status = status.worsen(HealthStatus::Degraded);
                reasons.push(reason);
            }
        }
    }

    fn cell_alarm(&self, reason: &str) -> Option<CellAlarm> {
        let (source, fields) = reason.split_once(':')?;
        let (kind, tail) = fields.split_once(':')?;
        let channel = match source {
            "tui_o" if !kind.is_empty() && !kind.contains(char::is_whitespace) => tail,
            "o_stall"
                if matches!(
                    kind,
                    "o_delivery_stalled" | "o_drained_turn_open" | "o_unwitnessed"
                ) =>
            {
                let (provider, channel) = tail.split_once(':')?;
                crate::services::provider::provider_registry()
                    .iter()
                    .any(|entry| entry.id == provider)
                    .then_some(channel)?
            }
            _ => return None,
        };
        if channel.starts_with(['+', '0']) {
            return None;
        }
        let channel = ChannelId::new(channel.parse::<NonZeroU64>().ok()?.get());
        self.contains(channel).then(|| CellAlarm {
            kind: kind.to_owned(),
            channel_id: channel.get(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{path::Path, sync::Arc, time::Instant};

    use super::*;
    use crate::services::tui_o::alarm::{AlarmHealth, AlarmRouter};

    #[test]
    fn provider_conflict_in_e2e_cell_preserves_node_health() {
        const CHANNEL: u64 = 8_654_003;
        let health = Arc::new(AlarmHealth::default());
        let router = AlarmRouter::new(None, None, Arc::clone(&health));
        router.provider_conflict_for_test(CHANNEL, Path::new("runtime"));

        let mut cells = E2eCells {
            marked_channels: BTreeSet::from([CHANNEL]),
            ..E2eCells::default()
        };
        let mut status = HealthStatus::Healthy;
        let mut reasons = Vec::new();
        cells.collect_alarms_from(health.current_at(Instant::now()), &mut status, &mut reasons);

        assert_eq!(status, HealthStatus::Healthy, "node reasons: {reasons:?}");
        assert!(reasons.is_empty());
        assert_eq!(cells.alarms.len(), 1);
        assert_eq!(cells.alarms[0].kind, "provider_conflict");
        assert_eq!(cells.alarms[0].channel_id, CHANNEL);
    }

    #[tokio::test]
    async fn stalled_cell_and_operational_writer_keep_separate_health_and_logs() {
        use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
        use crate::services::discord::health::{
            HealthRegistry, build_health_snapshot, test_support::LogSink,
            transcript_binding_stall as stall,
        };
        use crate::services::tui_o::{
            cutover::test_override,
            writer::progress::{ChannelProgress, Publisher},
        };

        if !test_override::isolated_binding_case(concat!(
            module_path!(),
            "::stalled_cell_and_operational_writer_keep_separate_health_and_logs"
        )) {
            return;
        }
        const CELL: u64 = 8_654_004;
        const LIVE: u64 = 8_654_005;
        let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        crate::config_live_reload::install(
            serde_json::from_value(serde_json::json!({
                "server": {}, "agents": [{"id":"cell", "name":"Cell", "channels":{
                    "claude":{"id":CELL.to_string(), "e2e_cell":true}
                }}]
            }))
            .unwrap(),
        );
        let _owned = test_override::force_channels(&[(CELL, ClaudeTui), (LIVE, ClaudeTui)]);
        let read = |channel_id| {
            stall::resolve_transcript_binding_stall(
                "claude",
                None,
                None,
                None,
                E2eCells::is_configured_cell,
                Some(true),
                stall::TurnFacts {
                    channel_id,
                    relay_attached: false,
                    turn_open: true,
                    turn_age_secs: Some(900),
                },
            )
        };
        let _writers = [CELL, LIVE].map(|channel_id| {
            let writer = Publisher::new(channel_id);
            writer.publish(ChannelProgress {
                debt: 1,
                serial: 10,
                ..Default::default()
            });
            assert_eq!(read(channel_id), stall::TranscriptBindingStall::None);
            writer
        });
        tokio::time::pause();
        tokio::time::advance(std::time::Duration::from_secs(400)).await;
        tokio::time::resume();
        let registry = HealthRegistry::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        shared
            .bot_connected
            .store(true, std::sync::atomic::Ordering::Relaxed);
        registry.register("claude".into(), shared).await;
        let sink = LogSink::default();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(sink.clone())
            .finish();
        crate::logging::test_capture::pin_callsite_interest();
        let _logs = tracing::subscriber::set_default(subscriber);
        for channel_id in [CELL, LIVE] {
            assert_eq!(
                read(channel_id),
                stall::TranscriptBindingStall::ODeliveryStalled
            );
            let node = serde_json::to_value(build_health_snapshot(&registry).await).unwrap();
            let reasons = &node["degraded_reasons"];
            if channel_id == CELL {
                assert_eq!(node["status"], "healthy", "{node}");
                assert_eq!(reasons, &serde_json::json!([]));
            } else {
                assert_eq!(node["status"], "degraded", "{node}");
                assert_eq!(
                    reasons,
                    &serde_json::json!([format!("o_stall:o_delivery_stalled:claude:{LIVE}")])
                );
            }
            assert_eq!(
                node["e2e_cells"]["alarms"],
                serde_json::json!([{"kind":"o_delivery_stalled", "channel_id":CELL}])
            );
        }
        let logs = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        let emitted = |level: &str, channel: u64| {
            logs.lines().any(|line| {
                line.contains(level)
                    && line.contains("o_delivery_stalled")
                    && line.contains(&format!("channel_id={channel}"))
            })
        };
        assert!(emitted("DEBUG", CELL), "{logs}");
        assert!(!emitted("WARN", CELL), "{logs}");
        assert!(emitted("WARN", LIVE), "{logs}");
    }

    #[test]
    fn malformed_stall_reasons_never_disappear_into_a_cell() {
        let mut cells = E2eCells {
            marked_channels: BTreeSet::from([8_654_006]),
            ..Default::default()
        };
        let bad = [
            "o_stall:o_delivery_stalled:8654006",
            "o_stall:o_delivery_stalled::8654006",
            "o_stall:o_delivery_stalled:claude:extra:8654006",
            "o_stall:o_delivery_stalled:claude:+8654006",
            "o_stall:unknown:claude:8654006",
            "o_stall:o_delivery_stalled:claude:0",
        ]
        .map(str::to_owned);
        let mut status = HealthStatus::Healthy;
        let mut reasons = Vec::new();
        cells.collect_alarms_from(bad.to_vec(), &mut status, &mut reasons);
        assert_eq!(reasons, bad);
        assert_eq!(status, HealthStatus::Degraded);
        assert!(cells.alarms.is_empty());
    }
}
