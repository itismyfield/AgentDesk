use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use poise::serenity_prelude::ChannelId;
use serde::Serialize;

use super::HealthStatus;
use crate::config::{self, AgentChannel};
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
                let marked = matches!(channel, AgentChannel::Detailed(binding) if binding.e2e_cell == Some(true));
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

    #[cfg(unix)]
    pub(super) fn record_relay_alarm(&mut self, channel: ChannelId, verdict: &str) {
        self.alarms.push(CellAlarm {
            kind: format!("relay_verdict_{verdict}"),
            channel_id: channel.get(),
        });
    }

    pub(super) fn collect_alarms(&mut self, status: &mut HealthStatus, reasons: &mut Vec<String>) {
        self.collect_alarms_from(
            alarm::health_reasons()
                .into_iter()
                .chain(super::transcript_binding_stall::health_reasons()),
            status,
            reasons,
        );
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
        let (kind, channel) = if let Some(stall) = reason.strip_prefix("o_stall:") {
            let (kind, source) = stall.split_once(':')?;
            let (_, channel) = source.split_once(':')?;
            (format!("o_stall_{kind}"), channel)
        } else {
            let (kind, channel) = reason.strip_prefix("tui_o:")?.split_once(':')?;
            (kind.to_owned(), channel)
        };
        let channel = ChannelId::new(channel.parse::<NonZeroU64>().ok()?.get());
        self.contains(channel).then(|| CellAlarm {
            kind,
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
    fn isolated_stall_does_not_hide_an_operational_stall() {
        let mut cells = E2eCells {
            marked_channels: BTreeSet::from([8959001]),
            ..E2eCells::default()
        };
        let mut status = HealthStatus::Healthy;
        let mut reasons = Vec::new();
        let cell = "o_stall:o_delivery_stalled:claude:8959001";
        let operational = "o_stall:o_delivery_stalled:claude:8959002";

        cells.collect_alarms_from([cell.to_owned()], &mut status, &mut reasons);
        assert_eq!(status, HealthStatus::Healthy);
        assert!(reasons.is_empty());
        assert_eq!(cells.alarms.len(), 1);
        assert_eq!(cells.alarms[0].kind, "o_stall_o_delivery_stalled");

        cells.collect_alarms_from([operational.to_owned()], &mut status, &mut reasons);
        assert_eq!(status, HealthStatus::Degraded);
        assert_eq!(reasons, [operational]);
    }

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
}
