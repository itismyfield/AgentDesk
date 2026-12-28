use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use crate::domain::ids::ChannelId;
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

#[cfg(unix)]
pub(in crate::services::discord) fn is_e2e_cell(channel_id: u64) -> bool {
    E2eCells::is_configured_cell(channel_id)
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
                crate::services::provider::registry::provider_registry()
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
}
