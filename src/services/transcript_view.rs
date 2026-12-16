use serde::Serialize;
use serde_json::Value;

pub mod storage;

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct TranscriptView {
    pub id: i64,
    pub turn_id: String,
    pub session_key: Option<String>,
    pub channel_id: Option<String>,
    pub agent_id: Option<String>,
    pub provider: Option<String>,
    pub dispatch_id: Option<String>,
    pub kanban_card_id: Option<String>,
    pub dispatch_title: Option<String>,
    pub card_title: Option<String>,
    pub github_issue_number: Option<i64>,
    pub user_message: String,
    pub assistant_message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_create_tokens: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<i64>,
    #[sqlx(skip)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[sqlx(skip)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<serde_json::Number>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_turn_ids: Option<Vec<String>>,
    pub events: Value,
    pub duration_ms: Option<i64>,
    pub created_at: String,
}

fn agreed<T: PartialEq>(mut values: impl Iterator<Item = T>) -> Option<T> {
    let first = values.next()?;
    values.all(|value| value == first).then_some(first)
}

impl TranscriptView {
    fn project_events(&mut self) {
        let Some(events) = self.events.as_array_mut() else {
            self.events = Value::Array(Vec::new());
            return;
        };
        events.retain(Value::is_object);
        let roots = events.iter().filter(|e| e["parent_span_id"].is_null());
        self.model = agreed(
            roots
                .clone()
                .filter(|e| {
                    matches!(
                        e["kind"].as_str(),
                        Some("assistant" | "tool_use" | "result" | "error")
                    )
                })
                .filter_map(|e| e["model"].as_str())
                .filter(|id| {
                    !id.is_empty()
                        && id.len() <= 128
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-_./:[]".contains(&b))
                }),
        )
        .map(str::to_owned);
        self.cost_usd = agreed(
            roots
                .filter(|e| matches!(e["kind"].as_str(), Some("result" | "error")))
                .filter_map(|e| e["cost_usd"].as_number())
                .filter(|n| n.as_f64().is_some_and(|value| value >= 0.0)),
        )
        .cloned();
        for fields in events.iter_mut().filter_map(Value::as_object_mut) {
            fields.remove("model");
            fields.remove("cost_usd");
            for key in ["exec_ms", "tokens", "queued_ms", "waiting_ms"] {
                if fields.get(key).is_some_and(|v| !v.is_u64()) {
                    fields.remove(key);
                }
            }
        }
    }
}
