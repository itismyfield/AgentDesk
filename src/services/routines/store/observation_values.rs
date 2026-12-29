use chrono::{DateTime, Utc};
use serde_json::{Map, Value};

pub(super) fn truncate_chars(value: &str, max_chars: usize) -> String {
    let mut chars = value.chars();
    let truncated: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{truncated}...")
    } else {
        truncated
    }
}

pub(in crate::services::routines) fn bounded_observation_push(
    observations: &mut Vec<Value>,
    total_bytes: &mut usize,
    max_items: usize,
    max_payload_bytes: usize,
    obs: Value,
) -> bool {
    if observations.len() >= max_items {
        return false;
    }
    let bytes = obs.to_string().len();
    if *total_bytes + bytes > max_payload_bytes {
        return false;
    }
    *total_bytes += bytes;
    observations.push(obs);
    true
}

fn json_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

fn json_count(value: &Value) -> u64 {
    value
        .get("count")
        .or_else(|| value.get("occurrences"))
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .clamp(1, 50)
}

fn insert_bounded_string_array(target: &mut Map<String, Value>, payload: &Value, key: &str) {
    let Some(items) = payload.get(key).and_then(Value::as_array) else {
        return;
    };
    let values = items
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(|item| Value::String(truncate_chars(item, 80)))
        .take(3)
        .collect::<Vec<_>>();
    if !values.is_empty() {
        target.insert(key.to_owned(), Value::Array(values));
    }
}

fn bounded_observation_value(payload: &Value) -> Value {
    let mut value = Map::new();
    for key in [
        "topic",
        "category",
        "source",
        "signature",
        "timestamp",
        "last_seen_at",
        "approved_at",
        "dispatched_at",
        "suggested_automation",
        "outcome_summary",
    ] {
        if let Some(text) = json_str(payload, key) {
            value.insert(key.to_owned(), Value::String(truncate_chars(text, 512)));
        }
    }
    for key in [
        "count",
        "occurrences",
        "weight",
        "score",
        "evidence_count",
        "evidence_age_ms",
    ] {
        if let Some(number) = payload.get(key).filter(|v| v.is_number()) {
            value.insert(key.to_owned(), number.clone());
        }
    }
    insert_bounded_string_array(&mut value, payload, "latest_examples");
    insert_bounded_string_array(&mut value, payload, "examples");
    Value::Object(value)
}

pub(super) fn precomputed_observation_from_kv(
    key: &str,
    raw_value: Option<&str>,
    now: DateTime<Utc>,
) -> Option<Value> {
    let payload: Value = serde_json::from_str(raw_value?.trim()).ok()?;
    let suffix = key.strip_prefix("routine_observation:").unwrap_or(key);
    let (source_kind, key_topic) = suffix.split_once(':').unwrap_or((suffix, suffix));
    let topic = json_str(&payload, "topic").unwrap_or(key_topic);
    let count = json_count(&payload);
    let (category, source) = match source_kind {
        "memento_digest" => ("memento-hygiene", "memento_digest"),
        "release_freshness" => ("release-freshness", "precomputed_digest"),
        _ => ("routine-candidate", "precomputed_digest"),
    };
    let category = json_str(&payload, "category").unwrap_or(category);
    let source = json_str(&payload, "source").unwrap_or(source);
    let signature = json_str(&payload, "signature")
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("{category}:{topic}"));
    let timestamp = json_str(&payload, "timestamp")
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| now.to_rfc3339());
    let weight = payload
        .get("weight")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| if count >= 5 { 2 } else { 1 })
        .clamp(1, 2);
    let value = bounded_observation_value(&payload);
    let example_key = if payload.get("latest_examples").is_some() {
        "latest_examples"
    } else {
        "examples"
    };
    let mut summary = format!("{topic}: {count} digest signal(s)");
    if let Some(items) = value[example_key].as_array() {
        let examples = items.iter().filter_map(Value::as_str).collect::<Vec<_>>();
        summary.push_str("; latest examples: ");
        summary.push_str(&examples.join(" | "));
    }
    Some(serde_json::json!({
        "key": key,
        "value": value,
        "timestamp": timestamp,
        "source": source,
        "category": category,
        "signature": signature,
        "summary": truncate_chars(&summary, 240),
        "weight": weight,
        "occurrences": count,
        "evidence_ref": format!("kv_meta:{key}"),
    }))
}
