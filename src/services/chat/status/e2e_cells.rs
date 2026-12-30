use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use crate::domain::ids::ChannelId;
use serde::Serialize;

use super::snapshot::status::HealthStatus;
use crate::config;
use crate::services::{chat::session_runtime::known_thread_parent, tui_o::alarm};

#[derive(Debug, Default, Serialize)]
pub struct E2eCells {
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
    pub fn new() -> Self {
        let mut bindings = BTreeMap::new();
        if let Some(config) = config::snapshot() {
            for (_, channel) in config.agents.iter().flat_map(|agent| agent.binding()) {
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

    pub fn is_configured_cell(channel_id: u64) -> bool {
        channel_id != 0 && Self::new().contains(ChannelId::new(channel_id))
    }

    pub fn is_empty(&self) -> bool {
        self.alarms.is_empty() && self.gateway_only_channels.is_empty()
    }

    pub fn contains(&self, channel: ChannelId) -> bool {
        if self.marked_channels.is_empty() {
            return false;
        }
        let id = known_thread_parent(channel).unwrap_or(channel.get());
        self.marked_channels.contains(&id)
    }

    pub fn record_gateway_only(&mut self, id: u64) -> bool {
        if id != 0 && self.contains(ChannelId::new(id)) {
            self.gateway_only_channels.insert(id);
            return true;
        }
        false
    }

    pub fn collect_alarms(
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
