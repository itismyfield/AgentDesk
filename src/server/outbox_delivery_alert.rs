use super::PendingMessageOutboxRow;

pub(super) fn outbox_alert_snippet(content: &str) -> String {
    const MAX: usize = 120;
    let trimmed = content.trim();
    let mut snippet: String = trimmed.chars().take(MAX).collect();
    if trimmed.chars().count() > MAX {
        snippet.push('…');
    }
    if snippet.is_empty() {
        snippet.push_str("(빈 내용)");
    }
    snippet
}

pub(super) fn note_terminal_outbox_delivery_failure(
    row: &PendingMessageOutboxRow,
    error_text: &str,
) {
    use adk_runtime::services::remote_agent_mailbox::{ASK_LOG_FINAL, ASK_LOG_REQUEST};
    if matches!(
        row.reason_code.as_deref(),
        Some(ASK_LOG_REQUEST | ASK_LOG_FINAL)
    ) {
        tracing::warn!("external call log delivery closed without confirmation");
        return;
    }
    let channel_id = row.target.strip_prefix("channel:").map(str::to_string);
    let decision =
        row.source == crate::services::message_outbox::routine_incident::DECISION_FOLLOWUP;
    let (target, error_text, content_snippet) = if decision {
        ("decision", "decision followup failed", String::new())
    } else {
        (
            row.target.as_str(),
            error_text,
            outbox_alert_snippet(&row.content),
        )
    };

    tracing::warn!(
        outbox_id = row.id,
        source = %row.source,
        target = %target,
        channel_id = channel_id.as_deref(),
        session_key = row.session_key.as_deref(),
        "[outbox] ❌ terminal delivery failure (silent-loss vector 3): {error_text}"
    );

    crate::services::observability::emit_agent_quality_event(
        crate::services::observability::AgentQualityEvent {
            source_event_id: Some(row.id.to_string()),
            correlation_id: row.session_key.clone(),
            agent_id: None,
            provider: None,
            channel_id,
            card_id: None,
            event_type: "outbox_delivery_failed".to_string(),
            payload: serde_json::json!({
                "outbox_id": row.id,
                "source": row.source,
                "target": target,
                "reason": error_text,
                "session_key": row.session_key,
                "content_snippet": content_snippet,
            }),
        },
    );
}
