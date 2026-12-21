use chrono::{FixedOffset, TimeZone, Utc};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Mutex};

const MAX_METRIC_RETENTION_HOURS: i64 = 7 * 24;
const KST_OFFSET_SECONDS: i32 = 9 * 60 * 60;

#[derive(Clone, Copy, Debug)]
enum MementoMetricAction {
    Request,
    RemoteCall,
    DedupHit,
}

#[derive(Clone, Copy, Debug, Default)]
struct CallCounts {
    request_count: u64,
    remote_call_count: u64,
    dedup_hit_count: u64,
}

impl CallCounts {
    fn record(&mut self, action: MementoMetricAction) {
        let slot = match action {
            MementoMetricAction::Request => &mut self.request_count,
            MementoMetricAction::RemoteCall => &mut self.remote_call_count,
            MementoMetricAction::DedupHit => &mut self.dedup_hit_count,
        };
        *slot = slot.saturating_add(1);
    }

    fn merge(&mut self, other: Self) {
        self.request_count = self.request_count.saturating_add(other.request_count);
        self.remote_call_count = self
            .remote_call_count
            .saturating_add(other.remote_call_count);
        self.dedup_hit_count = self.dedup_hit_count.saturating_add(other.dedup_hit_count);
    }

    fn as_json(self) -> Value {
        let dedup_rate = if self.request_count == 0 {
            0.0
        } else {
            self.dedup_hit_count as f64 / self.request_count as f64
        };

        json!({
            "request_count": self.request_count,
            "remote_call_count": self.remote_call_count,
            "dedup_hit_count": self.dedup_hit_count,
            "dedup_rate": dedup_rate,
        })
    }
}

#[derive(Debug, Default)]
struct HourBucket {
    total: CallCounts,
    tools: BTreeMap<&'static str, CallCounts>,
    feedback_triggers: BTreeMap<String, u64>,
}

static HOUR_BUCKETS: Mutex<BTreeMap<i64, HourBucket>> = Mutex::new(BTreeMap::new());

fn hour_start(timestamp: i64) -> i64 {
    timestamp - timestamp.rem_euclid(3600)
}

fn with_current_bucket(update: impl FnOnce(&mut HourBucket)) {
    let current = hour_start(Utc::now().timestamp());
    let oldest = current - (MAX_METRIC_RETENTION_HOURS - 1) * 3600;
    let mut buckets = HOUR_BUCKETS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    buckets.retain(|bucket_ts, _| *bucket_ts >= oldest);
    update(buckets.entry(current).or_default());
}

fn record_metric(tool_name: &'static str, action: MementoMetricAction) {
    with_current_bucket(|bucket| {
        bucket.total.record(action);
        bucket.tools.entry(tool_name).or_default().record(action);
    });
}

pub(crate) fn note_memento_tool_request(tool_name: &'static str) {
    record_metric(tool_name, MementoMetricAction::Request);
}

pub(crate) fn note_memento_remote_call(tool_name: &'static str) {
    record_metric(tool_name, MementoMetricAction::RemoteCall);
}

pub(crate) fn note_memento_dedup_hit(tool_name: &'static str) {
    record_metric(tool_name, MementoMetricAction::DedupHit);
}

pub fn note_memento_tool_feedback_trigger(trigger_type: &str) {
    let trigger_type = normalize_feedback_trigger_type(trigger_type);
    with_current_bucket(|bucket| {
        let count = bucket.feedback_triggers.entry(trigger_type).or_default();
        *count = count.saturating_add(1);
    });
}

fn tools_json<'a>(
    tools: impl IntoIterator<Item = (&'a &'static str, &'a CallCounts)>,
) -> serde_json::Map<String, Value> {
    tools
        .into_iter()
        .map(|(tool_name, counts)| (tool_name.to_string(), counts.as_json()))
        .collect()
}

pub fn memento_call_metrics_snapshot(window_hours: usize) -> Value {
    let window_hours = window_hours.clamp(1, 24 * 7);
    let now = Utc::now();
    let first_bucket_ts =
        hour_start(now.timestamp()) - (i64::try_from(window_hours).unwrap_or(1) - 1) * 3600;
    let kst = FixedOffset::east_opt(KST_OFFSET_SECONDS).expect("valid KST offset");

    let mut summary = CallCounts::default();
    let mut tools = BTreeMap::<&'static str, CallCounts>::new();
    let mut feedback_trigger_counts = BTreeMap::<String, u64>::new();
    let empty = HourBucket::default();

    let buckets = HOUR_BUCKETS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let hours = (0..window_hours)
        .map(|offset| {
            let bucket_ts = first_bucket_ts + i64::try_from(offset).unwrap_or(0) * 3600;
            let bucket_start = Utc
                .timestamp_opt(bucket_ts, 0)
                .single()
                .expect("valid hourly timestamp")
                .with_timezone(&kst)
                .to_rfc3339();
            let bucket = buckets.get(&bucket_ts).unwrap_or(&empty);
            summary.merge(bucket.total);
            for (tool_name, counts) in &bucket.tools {
                tools.entry(*tool_name).or_default().merge(*counts);
            }
            for (trigger_type, count) in &bucket.feedback_triggers {
                let total = feedback_trigger_counts
                    .entry(trigger_type.clone())
                    .or_default();
                *total = total.saturating_add(*count);
            }

            json!({
                "hour_start": bucket_start,
                "counts": bucket.total.as_json(),
                "tools": tools_json(&bucket.tools),
            })
        })
        .collect::<Vec<_>>();
    drop(buckets);

    let feedback_trigger_json = feedback_trigger_counts
        .into_iter()
        .map(|(trigger_type, count)| (trigger_type, json!(count)))
        .collect::<serde_json::Map<String, Value>>();
    json!({
        "generated_at": now.with_timezone(&kst).to_rfc3339(),
        "timezone": "Asia/Seoul",
        "window_hours": window_hours,
        "summary": summary.as_json(),
        "tools": tools_json(&tools),
        "searchObservability": {
            "feedback_counts_by_trigger_type": feedback_trigger_json,
        },
        "hours": hours,
    })
}

fn normalize_feedback_trigger_type(trigger_type: &str) -> String {
    match trigger_type.trim().to_ascii_lowercase().as_str() {
        "automatic" | "sampled" => "automatic".to_string(),
        "manual" | "voluntary" => "voluntary".to_string(),
        // #4308: terminal count after the model ignored both the first Stop
        // reminder and its one permitted retry. This is an observation, not a
        // successful manual/automatic tool_feedback call, so keep it distinct.
        "unsubmitted_stop_flush" => "unsubmitted_stop_flush".to_string(),
        _ => "voluntary".to_string(),
    }
}

#[cfg(test)]
// Covers the tool_feedback-trigger metric counter; the module keeps its historical name.
mod forget_ratio_tests {
    use super::*;

    #[test]
    fn unsubmitted_stop_flush_is_exposed_in_the_seven_day_process_snapshot() {
        let before = memento_call_metrics_snapshot(24 * 7)["searchObservability"]
            ["feedback_counts_by_trigger_type"]["unsubmitted_stop_flush"]
            .as_u64()
            .unwrap_or(0);

        note_memento_tool_feedback_trigger("unsubmitted_stop_flush");

        let after = memento_call_metrics_snapshot(24 * 7)["searchObservability"]
            ["feedback_counts_by_trigger_type"]["unsubmitted_stop_flush"]
            .as_u64()
            .unwrap_or(0);
        assert!(after >= before.saturating_add(1));
    }
}
