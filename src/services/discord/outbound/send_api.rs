use sqlx::PgPool;

use super::send_gate::{ManualOutboundOptions, send_manual_message};
use crate::domain::bot_role::UtilityBotRole;
use crate::domain::outbound::key::ManualOutboundDeliveryId;
use crate::services::chat::status::HealthRegistry;
use crate::services::message_outbox::source_registry::SendCallerClass;

pub async fn handle_send<'a>(
    registry: &HealthRegistry,
    pg_pool: Option<&PgPool>,
    body: &str,
) -> (&'a str, String) {
    handle_send_with_caller(registry, pg_pool, body, SendCallerClass::LoopbackInternal).await
}

pub async fn handle_send_with_caller<'a>(
    registry: &HealthRegistry,
    pg_pool: Option<&PgPool>,
    body: &str,
    caller_class: SendCallerClass,
) -> (&'a str, String) {
    let Ok(json) = serde_json::from_str::<serde_json::Value>(body) else {
        return (
            "400 Bad Request",
            r#"{"ok":false,"error":"invalid JSON"}"#.to_string(),
        );
    };

    let raw_target = json
        .get("target")
        .and_then(|v| v.as_str())
        .or_else(|| json.get("channel_id").and_then(|v| v.as_str()))
        .unwrap_or("");
    let target = if json.get("target").and_then(|v| v.as_str()).is_none()
        && !raw_target.trim().is_empty()
        && !raw_target.trim_start().starts_with("channel:")
    {
        format!("channel:{raw_target}")
    } else {
        raw_target.to_string()
    };
    let content = json
        .get("content")
        .and_then(|v| v.as_str())
        .or_else(|| json.get("message").and_then(|v| v.as_str()))
        .unwrap_or("");
    let source = json
        .get("source")
        .and_then(|v| v.as_str())
        .unwrap_or("system");
    let bot = json
        .get("bot")
        .and_then(|v| v.as_str())
        .unwrap_or(UtilityBotRole::Command.alias());
    let summary = json.get("summary").and_then(|v| v.as_str());
    let key = |field: &str| {
        json.get(field)
            .map(|value| {
                value
                    .as_str()
                    .ok_or("correlation_id and semantic_event_id must be strings")
            })
            .transpose()
    };
    let parsed = key("correlation_id").and_then(|correlation| {
        ManualOutboundDeliveryId::parse_optional(correlation, key("semantic_event_id")?)
    });
    let delivery_id = match parsed {
        Ok(id) => id,
        Err(error) => {
            return (
                "400 Bad Request",
                serde_json::json!({"ok":false,"error":error}).to_string(),
            );
        }
    };
    let transcript_options = parse_transcript_options(&json);

    send_manual_message(
        registry,
        pg_pool,
        (&target, content, source, bot),
        (summary, delivery_id),
        transcript_options,
        caller_class,
    )
    .await
    .reply()
}

fn parse_transcript_options(json: &serde_json::Value) -> ManualOutboundOptions {
    let record_transcript = json
        .get("record_transcript")
        .or_else(|| json.get("recordTranscript"))
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    let transcript_source_label = json
        .get("transcript_source_label")
        .or_else(|| json.get("transcriptSourceLabel"))
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    ManualOutboundOptions {
        record_transcript,
        transcript_source_label,
        ..ManualOutboundOptions::default()
    }
}

#[cfg(test)]
mod handle_send_contract_tests {
    use super::parse_transcript_options;

    #[tokio::test]
    async fn direct_send_rejects_invalid_delivery_keys_before_dispatch() {
        use serde_json::{Value, json};
        let registry = crate::services::chat::outbound::registry::new_registry();
        for invalid in [
            json!({"semantic_event_id":"x"}),
            json!({"correlation_id":"x"}),
            json!({"correlation_id":"  ","semantic_event_id":"y"}),
            json!({"correlation_id":2,"semantic_event_id":false}),
            json!({"correlation_id":null}),
        ] {
            let (status, body) = super::handle_send(&registry, None, &invalid.to_string()).await;
            assert_eq!(status, "400 Bad Request");
            let response: Value = serde_json::from_str(&body).unwrap();
            assert!(
                response["error"]
                    .as_str()
                    .unwrap()
                    .contains("correlation_id")
            );
        }
    }

    #[test]
    fn transcript_recording_is_opt_in_and_accepts_both_json_spellings() {
        let default_options = parse_transcript_options(&serde_json::json!({}));
        assert!(!default_options.record_transcript);
        assert!(default_options.transcript_source_label.is_none());

        let snake = parse_transcript_options(&serde_json::json!({
            "record_transcript": true,
            "transcript_source_label": " morning-briefing "
        }));
        assert!(snake.record_transcript);
        assert_eq!(
            snake.transcript_source_label.as_deref(),
            Some("morning-briefing")
        );

        let camel = parse_transcript_options(&serde_json::json!({
            "recordTranscript": true,
            "transcriptSourceLabel": "daily-briefing"
        }));
        assert!(camel.record_transcript);
        assert_eq!(
            camel.transcript_source_label.as_deref(),
            Some("daily-briefing")
        );
    }
}
