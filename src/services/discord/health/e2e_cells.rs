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

    fn contains(&self, channel: NonZeroU64) -> bool {
        if self.marked_channels.is_empty() {
            return false;
        }
        // Both Discord parent checks populate this cache after confirming the thread kind.
        let id = known_thread_parent(ChannelId::new(channel.get())).unwrap_or(channel.get());
        self.marked_channels.contains(&id)
    }

    pub(super) fn record_gateway_only(&mut self, id: u64) -> bool {
        if NonZeroU64::new(id).is_some_and(|channel| self.contains(channel)) {
            self.gateway_only_channels.insert(id);
            return true;
        }
        false
    }

    pub(super) fn collect_alarms(&mut self, status: &mut HealthStatus, reasons: &mut Vec<String>) {
        for reason in alarm::health_reasons() {
            if let Some(alarm) = self.cell_alarm(&reason) {
                self.alarms.push(alarm);
            } else {
                *status = status.worsen(HealthStatus::Degraded);
                reasons.push(reason);
            }
        }
    }

    fn cell_alarm(&self, reason: &str) -> Option<CellAlarm> {
        let (kind, channel) = reason.strip_prefix("tui_o:")?.split_once(':')?;
        let channel = channel.parse().ok()?;
        self.contains(channel).then(|| CellAlarm {
            kind: kind.to_owned(),
            channel_id: channel.get(),
        })
    }
}
