use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct KanbanConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager_channel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadlock_manager_channel_id: Option<String>,
    /// #3561 — operator override for the relay-signal alert threshold. When
    /// set, every per-hour relay invariant signal (terminal-ack timeout,
    /// uncommitted-inflight-cleared, owner-unknown, offset invariant
    /// violation) fires once its hourly window count reaches this value,
    /// overriding the conservative per-signal code defaults. `None` keeps the
    /// built-in defaults. A crossing is reported as a WARN log line plus an
    /// observability event; there is no Discord alert target (#5993).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_alert_threshold: Option<u32>,
}

impl KanbanConfig {
    pub fn is_empty(&self) -> bool {
        self.manager_channel_id.is_none()
            && self.deadlock_manager_channel_id.is_none()
            && self.relay_alert_threshold.is_none()
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct ReviewConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rounds: Option<u32>,
}

impl ReviewConfig {
    pub fn is_empty(&self) -> bool {
        self.enabled.is_none() && self.max_rounds.is_none()
    }
}
