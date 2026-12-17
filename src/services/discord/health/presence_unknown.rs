use std::collections::BTreeMap;

use poise::serenity_prelude::ChannelId;
use serde_json::{Value, json};

use super::{HealthStatus, e2e_cells::E2eCells};
use crate::services::discord::turn_presence::supervisor::{UnknownSnapshot, unknown_snapshots};

pub(crate) fn attach_turn_presence_unknown(
    status: &mut HealthStatus,
    reasons: &mut Vec<Value>,
    body: &mut Value,
    detailed: bool,
) {
    let cells = std::cell::LazyCell::new(E2eCells::new);
    project(
        unknown_snapshots(),
        |id| id != 0 && cells.contains(ChannelId::new(id)),
        status,
        reasons,
        body,
        detailed,
    );
}

fn project(
    snapshots: Vec<UnknownSnapshot>,
    is_cell: impl Fn(u64) -> bool,
    status: &mut HealthStatus,
    reasons: &mut Vec<Value>,
    body: &mut Value,
    detailed: bool,
) {
    let mut groups: BTreeMap<String, BTreeMap<u64, UnknownSnapshot>> = BTreeMap::new();
    let mut cell_alarms = BTreeMap::new();
    for snapshot in snapshots {
        if is_cell(snapshot.channel_id) {
            let oldest = cell_alarms.entry(snapshot.channel_id).or_default();
            let observed = (snapshot.elapsed_secs, snapshot.reason);
            if observed > *oldest {
                *oldest = observed;
            }
            continue;
        }
        let key = format!(
            "turn_presence_unknown:{}:{}:{}:{}",
            snapshot.provider,
            agent_component(snapshot.agent_id.as_deref()),
            snapshot.reason,
            snapshot.hold_leaf.as_deref().unwrap_or("none")
        );
        let channels = groups.entry(key).or_default();
        if channels
            .get(&snapshot.channel_id)
            .is_none_or(|previous| snapshot.elapsed_secs > previous.elapsed_secs)
        {
            channels.insert(snapshot.channel_id, snapshot);
        }
    }
    if !cell_alarms.is_empty() {
        let cells = &mut body["e2e_cells"];
        if cells.is_null() {
            *cells = json!(E2eCells::default());
        }
        let alarms = cell_alarms.into_iter().map(|(channel_id, (_, reason))| {
            json!({"kind": format!("turn_presence_unknown:{reason}"), "channel_id": channel_id})
        });
        match &mut cells["alarms"] {
            Value::Array(existing) => existing.extend(alarms),
            slot => *slot = Value::Array(alarms.collect()),
        }
    }
    if !groups.is_empty() {
        *status = status.worsen(HealthStatus::Degraded);
    }
    let mut details = Vec::new();
    for (key, channels) in groups {
        let oldest = channels
            .values()
            .map(|snapshot| snapshot.elapsed_secs)
            .max()
            .unwrap_or_default();
        reasons.push(json!(format!("{key}:{}:{oldest}", channels.len())));
        if detailed {
            details.extend(channels.into_values().map(detail));
        }
    }
    if detailed {
        body["turn_presence_unknown"] = Value::Array(details);
    }
}

fn agent_component(agent: Option<&str>) -> String {
    let Some(agent) = agent else {
        return "~".to_string();
    };
    let mut encoded = String::new();
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for byte in agent.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }
    encoded
}

fn detail(snapshot: UnknownSnapshot) -> Value {
    json!({
        "channel_id": snapshot.channel_id,
        "provider": snapshot.provider,
        "agent_id": snapshot.agent_id,
        "reason": snapshot.reason,
        "hold_leaf": snapshot.hold_leaf,
        "unknown_since": snapshot.unknown_since,
        "elapsed_secs": snapshot.elapsed_secs,
        "observed_reason": snapshot.observed_reason,
        "observation_progress": snapshot.observation_progress,
        "notice_state": snapshot.notice_state,
        "notice_store_error": snapshot.notice_store_error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn e2e_cell_unknown_stays_out_of_node_health() {
        const CELL: u64 = 8_478_001;
        const LIVE: u64 = 8_478_002;
        let snapshot = |channel_id, elapsed_secs| UnknownSnapshot {
            channel_id,
            provider: "codex".into(),
            agent_id: None,
            reason: "hosted_active_or_unknown".into(),
            hold_leaf: None,
            unknown_since: chrono::DateTime::UNIX_EPOCH,
            elapsed_secs,
            observed_reason: "hosted_active_or_unknown".into(),
            observation_progress: "settled".into(),
            notice_state: "none".into(),
            notice_store_error: None,
        };
        let cell_alarm =
            json!({"kind": "turn_presence_unknown:hosted_active_or_unknown", "channel_id": CELL});
        let existing = json!({"kind": "provider_conflict", "channel_id": CELL});
        for mixed in [false, true] {
            let mut snapshots = vec![snapshot(CELL, 120), snapshot(CELL, 90)];
            let mut body = json!({});
            if mixed {
                snapshots.push(snapshot(LIVE, 300));
                body["e2e_cells"] = json!({"alarms": [existing], "gateway_only_channels": [CELL]});
            }
            let mut status = HealthStatus::Healthy;
            let mut reasons = Vec::new();
            project(
                snapshots,
                |id| id == CELL,
                &mut status,
                &mut reasons,
                &mut body,
                true,
            );

            let alarms = body["e2e_cells"]["alarms"].as_array().unwrap();
            assert_eq!(
                alarms.iter().filter(|alarm| *alarm == &cell_alarm).count(),
                1
            );
            if mixed {
                assert_eq!(status, HealthStatus::Degraded);
                assert_eq!(
                    reasons,
                    [json!(
                        "turn_presence_unknown:codex:~:hosted_active_or_unknown:none:1:300"
                    )]
                );
                let rows = body["turn_presence_unknown"].as_array().unwrap();
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0]["channel_id"], LIVE);
                assert_eq!(rows[0]["elapsed_secs"], 300);
                assert_eq!(alarms.len(), 2);
                assert!(alarms.contains(&existing));
                assert_eq!(body["e2e_cells"]["gateway_only_channels"], json!([CELL]));
            } else {
                assert_eq!(status, HealthStatus::Healthy);
                assert!(reasons.is_empty());
                assert_eq!(body["turn_presence_unknown"], json!([]));
                assert_eq!(alarms.len(), 1);
            }
        }
    }
}
