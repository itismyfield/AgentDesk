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

pub(super) fn bounded_observation_push(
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

fn insert_bounded_json_string(target: &mut Map<String, Value>, payload: &Value, key: &str) {
    if let Some(value) = json_str(payload, key) {
        target.insert(key.to_owned(), Value::String(truncate_chars(value, 512)));
    }
}

fn insert_json_number(target: &mut Map<String, Value>, payload: &Value, key: &str) {
    if let Some(value) = payload.get(key).filter(|value| value.is_number()) {
        target.insert(key.to_owned(), value.clone());
    }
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
        insert_bounded_json_string(&mut value, payload, key);
    }
    for key in [
        "count",
        "occurrences",
        "weight",
        "score",
        "evidence_count",
        "evidence_age_ms",
    ] {
        insert_json_number(&mut value, payload, key);
    }
    insert_bounded_string_array(&mut value, payload, "latest_examples");
    insert_bounded_string_array(&mut value, payload, "examples");
    Value::Object(value)
}

fn default_observation_category(source_kind: &str) -> &'static str {
    match source_kind {
        "memento_digest" => "memento-hygiene",
        "release_freshness" => "release-freshness",
        _ => "routine-candidate",
    }
}

fn default_observation_source(source_kind: &str) -> &'static str {
    match source_kind {
        "memento_digest" => "memento_digest",
        "release_freshness" => "precomputed_digest",
        _ => "precomputed_digest",
    }
}

pub(super) fn precomputed_observation_from_kv(
    key: &str,
    raw_value: Option<&str>,
    now: DateTime<Utc>,
) -> Option<Value> {
    let payload: Value = serde_json::from_str(raw_value?.trim()).ok()?;
    let suffix = key.strip_prefix("routine_observation:").unwrap_or(key);
    let (source_kind, key_topic) = suffix
        .split_once(':')
        .map(|(kind, topic)| (kind, topic))
        .unwrap_or((suffix, suffix));
    let topic = json_str(&payload, "topic").unwrap_or(key_topic);
    let count = json_count(&payload);
    let category =
        json_str(&payload, "category").unwrap_or_else(|| default_observation_category(source_kind));
    let source =
        json_str(&payload, "source").unwrap_or_else(|| default_observation_source(source_kind));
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
    let latest_examples = payload
        .get("latest_examples")
        .or_else(|| payload.get("examples"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(|example| truncate_chars(example.trim(), 80))
                .filter(|example| !example.is_empty())
                .take(3)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let example_suffix = if latest_examples.is_empty() {
        String::new()
    } else {
        format!("; latest examples: {}", latest_examples.join(" | "))
    };
    let summary = truncate_chars(
        &format!("{topic}: {count} digest signal(s){example_suffix}"),
        240,
    );
    let value = bounded_observation_value(&payload);

    Some(serde_json::json!({
        "key": key,
        "value": value,
        "timestamp": timestamp,
        "source": source,
        "category": category,
        "signature": signature,
        "summary": summary,
        "weight": weight,
        "occurrences": count,
        "evidence_ref": format!("kv_meta:{key}"),
    }))
}
