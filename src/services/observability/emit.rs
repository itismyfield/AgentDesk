use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::events;
use super::helpers::{normalize_string, queued_quality_event};
use super::metrics;
use super::pg_io::insert_turn_completion;
use super::turn_lifecycle;
use super::{
    AgentQualityEvent, CounterBucket, CounterDelta, CounterKey, InvariantViolation, QueuedEvent,
    QueuedQualityEvent, WorkerMessage, runtime,
};

#[allow(clippy::too_many_arguments)]
pub fn emit_turn_finished_with_dispatch_kind(
    provider: &str,
    channel_id: u64,
    session_key: Option<&str>,
    turn_id: Option<&str>,
    outcome: &str,
    duration_ms: i64,
    tmux_handoff: bool,
    dispatch_kind: Option<&str>,
) {
    let draft = turn_finished(
        provider,
        channel_id,
        session_key,
        turn_id,
        outcome,
        duration_ms,
        tmux_handoff,
        dispatch_kind,
    );
    if let Some(draft) = draft {
        draft.emit();
    }
}

#[allow(clippy::too_many_arguments)]
fn turn_finished(
    provider: &str,
    channel_id: u64,
    session_key: Option<&str>,
    turn_id: Option<&str>,
    outcome: &str,
    duration_ms: i64,
    tmux_handoff: bool,
    dispatch_kind: Option<&str>,
) -> Option<EventDraft> {
    let normalized_outcome = normalize_string(outcome);
    let dispatch_kind = dispatch_kind.and_then(normalize_string);
    let is_success = matches!(
        normalized_outcome.as_deref(),
        Some("completed") | Some("tmux_handoff")
    );
    draft_event(
        "turn_finished",
        Some(provider),
        Some(channel_id),
        session_key,
        turn_id,
        normalized_outcome.as_deref(),
        CounterDelta {
            turn_successes: u64::from(is_success),
            turn_failures: u64::from(!is_success),
            ..CounterDelta::default()
        },
        json!({
            "duration_ms": duration_ms.max(0),
            "tmux_handoff": tmux_handoff,
            "dispatch_kind": dispatch_kind.as_deref(),
        }),
    )
}

pub struct RecordedTurnCompletion {
    quality: AgentQualityEvent,
    finished: Option<EventDraft>,
}

impl RecordedTurnCompletion {
    pub fn show(self) {
        if let Some(queued) = queued_quality_event(&self.quality) {
            show_quality_event(&queued, self.quality.payload);
        }
        if let Some(finished) = self.finished {
            finished.show();
        }
    }
}

pub async fn record_turn_completion(
    conn: &mut sqlx::PgConnection,
    quality: AgentQualityEvent,
    (provider, channel_id, session_key): (&str, u64, Option<&str>),
    (outcome, duration_ms): (&str, i64),
) -> anyhow::Result<RecordedTurnCompletion> {
    let finished = turn_finished(
        provider,
        channel_id,
        session_key,
        quality.source_event_id.as_deref(),
        outcome,
        duration_ms,
        false,
        None,
    );
    insert_turn_completion(
        conn,
        queued_quality_event(&quality).as_ref(),
        finished.as_ref().map(|draft| &draft.queued),
    )
    .await?;
    Ok(RecordedTurnCompletion { quality, finished })
}

pub fn record_cluster_event(
    event_type: &str,
    component: &str,
    reason: Option<&str>,
    mut payload: Value,
) {
    if let Some(fields) = payload.as_object_mut() {
        fields.insert("component".into(), json!(component));
        fields.insert("reason".into(), json!(reason));
    }
    emit_event(
        event_type,
        None,
        None,
        None,
        None,
        reason,
        CounterDelta::default(),
        payload,
    );
}

pub fn emit_turn_cancelled(
    provider: Option<&str>,
    channel_id: Option<u64>,
    session_key: Option<&str>,
    turn_id: Option<&str>,
    details: turn_lifecycle::TurnCancellationDetails,
) {
    let mut payload = serde_json::to_value(&details).unwrap_or_else(|_| json!({}));
    if let Value::Object(fields) = &mut payload {
        fields.insert("session_key".to_string(), json!(session_key));
        fields.insert("turn_id".to_string(), json!(turn_id));
    }
    emit_event(
        "turn_cancelled",
        provider,
        channel_id,
        session_key,
        turn_id,
        Some("cancelled"),
        CounterDelta::default(),
        payload,
    );
}

pub fn record_invariant_check(condition: bool, violation: InvariantViolation<'_>) -> bool {
    record_invariant_check_with_severity(condition, violation, InvariantSeverity::Error)
}

enum_labels!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum InvariantSeverity {
        Error => "error",
        Warn => "warn",
        Debug => "debug",
    }
    pub fn as_str(self) -> &'static str
);

const INVARIANT_WARN_DOWNGRADE_SUFFIX: &str = "(downgraded to WARN)";

macro_rules! emit_invariant_log {
    ($level:ident, $severity:ident, $invariant:expr, $violation:expr $(, $path:expr)?) => {{
        tracing::$level!(
            invariant = %$invariant,
            provider = $violation.provider.unwrap_or_default(),
            channel_id = $violation.channel_id.unwrap_or_default(),
            session_key = $violation.session_key.unwrap_or_default(),
            turn_id = $violation.turn_id.unwrap_or_default(),
            code_location = $violation.code_location,
            $(path = $path,)?
            response_offset = $violation.details.get("response_offset").map(tracing::field::display),
            "[invariant] {}",
            $violation.message
        );
        #[cfg(any(test, feature = "test-support"))]
        invariant_log_test_capture::record(
            InvariantSeverity::$severity,
            &$invariant,
            format!("[invariant] {}", $violation.message),
        );
    }};
    (warn, $invariant:expr, $violation:expr) => {{
        tracing::warn!(
            invariant = %$invariant,
            provider = $violation.provider.unwrap_or_default(),
            channel_id = $violation.channel_id.unwrap_or_default(),
            session_key = $violation.session_key.unwrap_or_default(),
            turn_id = $violation.turn_id.unwrap_or_default(),
            code_location = $violation.code_location,
            response_offset = $violation.details.get("response_offset").map(tracing::field::display),
            "[invariant] {} {}",
            $violation.message,
            INVARIANT_WARN_DOWNGRADE_SUFFIX
        );
        #[cfg(any(test, feature = "test-support"))]
        invariant_log_test_capture::record(
            InvariantSeverity::Warn,
            &$invariant,
            format!(
                "[invariant] {} {}",
                $violation.message, INVARIANT_WARN_DOWNGRADE_SUFFIX
            ),
        );
    }};
}

#[cfg(any(test, feature = "test-support"))]
mod invariant_log_test_capture {
    use std::cell::RefCell;

    use super::InvariantSeverity;

    #[derive(Debug, PartialEq, Eq)]
    pub(super) struct CapturedInvariantLog {
        pub(super) severity: InvariantSeverity,
        pub(super) invariant: String,
        pub(super) rendered_message: String,
    }

    thread_local! {
        static CAPTURE: RefCell<Option<Vec<CapturedInvariantLog>>> = const { RefCell::new(None) };
    }

    struct CaptureGuard {
        active: bool,
    }

    impl CaptureGuard {
        fn begin() -> Self {
            CAPTURE.with(|slot| {
                let previous = slot.borrow_mut().replace(Vec::new());
                assert!(previous.is_none(), "nested invariant log test capture");
            });
            Self { active: true }
        }

        fn finish(mut self) -> Vec<CapturedInvariantLog> {
            self.active = false;
            CAPTURE.with(|slot| slot.borrow_mut().take().unwrap_or_default())
        }
    }

    impl Drop for CaptureGuard {
        fn drop(&mut self) {
            if self.active {
                CAPTURE.with(|slot| {
                    slot.borrow_mut().take();
                });
            }
        }
    }

    pub(super) fn record(severity: InvariantSeverity, invariant: &str, rendered_message: String) {
        CAPTURE.with(|slot| {
            if let Some(logs) = slot.borrow_mut().as_mut() {
                logs.push(CapturedInvariantLog {
                    severity,
                    invariant: invariant.to_string(),
                    rendered_message,
                });
            }
        });
    }

    pub(super) fn capture<T>(run: impl FnOnce() -> T) -> (T, Vec<CapturedInvariantLog>) {
        let guard = CaptureGuard::begin();
        let result = run();
        (result, guard.finish())
    }
}

pub fn record_invariant_check_with_severity(
    condition: bool,
    violation: InvariantViolation<'_>,
    severity: InvariantSeverity,
) -> bool {
    if condition {
        return true;
    }

    let invariant = normalize_string(violation.invariant).unwrap_or_else(|| "unknown".to_string());
    match severity {
        InvariantSeverity::Error => emit_invariant_log!(error, Error, invariant, violation),
        InvariantSeverity::Warn => emit_invariant_log!(warn, invariant, violation),
        InvariantSeverity::Debug => emit_invariant_log!(
            debug,
            Debug,
            invariant,
            violation,
            violation
                .details
                .get("path")
                .and_then(serde_json::Value::as_str)
        ),
    }

    emit_event(
        "invariant_violation",
        violation.provider,
        violation.channel_id,
        violation.session_key,
        violation.turn_id,
        Some(invariant.as_str()),
        CounterDelta {
            guard_fires: 1,
            ..CounterDelta::default()
        },
        json!({
            "invariant": invariant,
            "code_location": violation.code_location,
            "message": violation.message,
            "severity": severity.as_str(),
            "details": violation.details,
        }),
    );
    false
}

pub fn emit_intake_latency_spans(
    provider: &str,
    channel_id: u64,
    outcome: &str,
    prep_to_input_ms: Option<u64>,
    accept_to_input_ms: Option<u64>,
) {
    emit_event(
        "intake_latency_spans",
        Some(provider),
        Some(channel_id),
        None,
        None,
        normalize_string(outcome).as_deref(),
        CounterDelta::default(),
        json!({
            "outcome": normalize_string(outcome),
            "prep_to_input_ms": prep_to_input_ms,
            "accept_to_input_ms": accept_to_input_ms,
        }),
    );
}

#[allow(clippy::too_many_arguments)]
pub fn emit_relay_delete(
    provider: &str,
    channel_id: u64,
    message_id: u64,
    session_key: Option<&str>,
    turn_id: Option<&str>,
    source: &str,
    operation_kind: &str,
    outcome: &str,
    detail: Option<&str>,
) {
    emit_event(
        "relay_delete",
        Some(provider),
        Some(channel_id),
        session_key,
        turn_id,
        normalize_string(outcome).as_deref(),
        CounterDelta::default(),
        json!({
            "message_id": message_id,
            "source": normalize_string(source),
            "operation_kind": normalize_string(operation_kind),
            "outcome": normalize_string(outcome),
            "detail": detail.and_then(normalize_string),
        }),
    );
}

pub fn emit_relay_delete_result<E: std::fmt::Display>(
    provider: &str,
    channel_id: u64,
    message_id: u64,
    source: &str,
    operation_kind: &str,
    result: &Result<(), E>,
) {
    let detail = result.as_ref().err().map(|error| error.to_string());
    emit_relay_delete(
        provider,
        channel_id,
        message_id,
        None,
        None,
        source,
        operation_kind,
        if result.is_ok() {
            "committed"
        } else {
            "failed"
        },
        detail.as_deref(),
    );
}

pub fn emit_agent_quality_event(event: AgentQualityEvent) {
    let Some(queued) = queued_quality_event(&event) else {
        return;
    };
    show_quality_event(&queued, event.payload);
    if let Some(sender) = super::worker::worker_sender() {
        let _ = sender.send(WorkerMessage::QualityEvent(queued));
    }
}

fn show_quality_event(queued: &QueuedQualityEvent, payload: Value) {
    let channel_id = queued
        .channel_id
        .as_deref()
        .and_then(|value| value.parse::<u64>().ok());
    events::record_emitted(
        "agent_quality_event",
        channel_id,
        queued.provider.as_deref(),
        enrich_payload_with_correlation(
            json!({
                "source_event_id": queued.source_event_id.clone(),
                "correlation_id": queued.correlation_id.clone(),
                "agent_id": queued.agent_id.clone(),
                "provider": queued.provider.clone(),
                "channel_id": queued.channel_id.clone(),
                "card_id": queued.card_id.clone(),
                "quality_event_type": queued.event_type.clone(),
                "payload": payload,
            }),
            None,
            None,
            Some(queued.event_type.as_str()),
        ),
    );
}

struct EventDraft {
    queued: QueuedEvent,
    channel_id: Option<u64>,
    counter_delta: CounterDelta,
    payload: Value,
}

impl EventDraft {
    fn show(&self) {
        let queued = &self.queued;
        if !self.counter_delta.is_zero()
            && let (Some(provider), Some(channel_id)) = (&queued.provider, &queued.channel_id)
        {
            let bucket = runtime()
                .counters
                .entry(CounterKey {
                    provider: provider.clone(),
                    channel_id: channel_id.clone(),
                })
                .or_insert_with(|| Arc::new(CounterBucket::default()))
                .clone();
            bucket.apply(self.counter_delta);
        }
        if let (Some(provider), Some(channel_id)) = (queued.provider.as_deref(), self.channel_id) {
            if self.counter_delta.turn_successes > 0 {
                metrics::record_success(channel_id, provider);
            }
            if self.counter_delta.turn_failures > 0 {
                metrics::record_fail(channel_id, provider);
            }
        }

        events::record_emitted(
            queued.event_type.as_str(),
            self.channel_id,
            queued.provider.as_deref(),
            enrich_payload_with_correlation(
                self.payload.clone(),
                queued.session_key.as_deref(),
                queued.turn_id.as_deref(),
                queued.status.as_deref(),
            ),
        );
    }

    fn emit(self) {
        self.show();
        if let Some(sender) = super::worker::worker_sender() {
            let _ = sender.send(WorkerMessage::Event(self.queued));
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_event(
    event_type: &str,
    provider: Option<&str>,
    channel_id: Option<u64>,
    session_key: Option<&str>,
    turn_id: Option<&str>,
    status: Option<&str>,
    counter_delta: CounterDelta,
    payload: Value,
) {
    let draft = draft_event(
        event_type,
        provider,
        channel_id,
        session_key,
        turn_id,
        status,
        counter_delta,
        payload,
    );
    if let Some(draft) = draft {
        draft.emit();
    }
}

#[allow(clippy::too_many_arguments)]
fn draft_event(
    event_type: &str,
    provider: Option<&str>,
    channel_id: Option<u64>,
    session_key: Option<&str>,
    turn_id: Option<&str>,
    status: Option<&str>,
    counter_delta: CounterDelta,
    payload: Value,
) -> Option<EventDraft> {
    let queued = QueuedEvent {
        event_type: normalize_string(event_type)?,
        provider: provider.and_then(normalize_string),
        channel_id: channel_id.map(|value| value.to_string()),
        session_key: session_key.and_then(normalize_string),
        turn_id: turn_id.and_then(normalize_string),
        status: status.and_then(normalize_string),
        payload_json: serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string()),
    };
    Some(EventDraft {
        queued,
        channel_id,
        counter_delta,
        payload,
    })
}

fn enrich_payload_with_correlation(
    payload: Value,
    session_key: Option<&str>,
    turn_id: Option<&str>,
    status: Option<&str>,
) -> Value {
    let mut fields = match payload {
        Value::Object(fields) => fields,
        other => {
            let mut fields = Map::new();
            fields.insert("payload".to_string(), other);
            fields
        }
    };

    insert_if_absent(&mut fields, "session_key", session_key);
    insert_if_absent(&mut fields, "turn_id", turn_id);
    insert_if_absent(&mut fields, "status", status);

    Value::Object(fields)
}

fn insert_if_absent(fields: &mut Map<String, Value>, key: &str, value: Option<&str>) {
    if fields.contains_key(key) {
        return;
    }
    if let Some(value) = value {
        fields.insert(key.to_string(), json!(value));
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

#[cfg(test)]
pub(crate) mod tests {
    use super::test_support::every_emit_surface_records_one_recent_event_scenario;
    use super::*;

    #[test]
    fn every_emit_surface_records_one_recent_event() {
        let _ = crate::services::observability::events::test_capture::capture_sync(|| {
            every_emit_surface_records_one_recent_event_scenario(|| {})
        });
    }

    #[test]
    fn invariant_violation_persists_its_severity_5500() {
        let _guard = super::super::test_runtime_lock();
        super::super::reset_for_tests();

        for (severity, expected, marker) in [
            (InvariantSeverity::Error, "error", "5500-error-marker"),
            (InvariantSeverity::Warn, "warn", "5500-warn-marker"),
            (InvariantSeverity::Debug, "debug", "5500-debug-marker"),
        ] {
            assert!(!record_invariant_check_with_severity(
                false,
                InvariantViolation {
                    provider: Some("Claude"),
                    channel_id: Some(5500),
                    session_key: None,
                    turn_id: None,
                    invariant: "response_sent_offset_monotonic",
                    code_location: "src/services/observability/emit.rs:test",
                    message: marker,
                    details: json!({"marker": marker}),
                },
                severity,
            ));

            let events = events::recent(50);
            let mine: Vec<_> = events
                .iter()
                .filter(|event| {
                    event.event_type == "invariant_violation"
                        && event.payload["details"]["marker"] == json!(marker)
                })
                .collect();
            assert_eq!(
                mine.len(),
                1,
                "exactly one event must carry this iteration's marker: {events:?}"
            );
            assert_eq!(
                mine[0].payload["severity"],
                json!(expected),
                "the persisted payload must name the severity ({expected})"
            );
        }
    }

    #[test]
    fn relay_delete_records_required_fields_and_outcome() {
        let _guard = super::super::test_runtime_lock();
        super::super::reset_for_tests();

        emit_relay_delete(
            "Codex",
            42,
            7777,
            Some("session-delete"),
            Some("turn-delete"),
            "turn_bridge_watcher_orphan_spinner_cleanup",
            "delete_nonterminal",
            "skipped_committed_terminal",
            Some(" guarded "),
        );

        let events = events::recent(50);
        let event = events
            .iter()
            .find(|event| event.event_type == "relay_delete")
            .expect("relay_delete should be in recent ring");
        assert_eq!(event.provider.as_deref(), Some("codex"));
        assert_eq!(event.channel_id, Some(42));
        assert_eq!(event.payload["message_id"], 7777);
        assert_eq!(
            event.payload["source"],
            "turn_bridge_watcher_orphan_spinner_cleanup"
        );
        assert_eq!(event.payload["operation_kind"], "delete_nonterminal");
        assert_eq!(event.payload["outcome"], "skipped_committed_terminal");
        assert_eq!(event.payload["detail"], "guarded");
        assert_eq!(event.payload["status"], "skipped_committed_terminal");
    }

    #[test]
    fn warn_severity_invariant_still_emits_event_without_error_level() {
        let _guard = super::super::test_runtime_lock();
        super::super::reset_for_tests();

        assert!(record_invariant_check_with_severity(
            true,
            InvariantViolation {
                provider: Some("Codex"),
                channel_id: Some(7),
                session_key: None,
                turn_id: None,
                invariant: "last_offset_monotonic",
                code_location: "src/services/observability/emit.rs:test",
                message: "should not fire",
                details: json!({}),
            },
            InvariantSeverity::Warn,
        ));

        assert!(!record_invariant_check_with_severity(
            false,
            InvariantViolation {
                provider: Some("Codex"),
                channel_id: Some(7),
                session_key: None,
                turn_id: None,
                invariant: "last_offset_monotonic",
                code_location: "src/services/observability/emit.rs:test",
                message: "warn-selected violation",
                details: json!({"downgraded": true}),
            },
            InvariantSeverity::Warn,
        ));

        let events = events::recent(50);
        let downgraded_events: Vec<_> = events
            .iter()
            .filter(|event| {
                event.event_type == "invariant_violation"
                    && event.payload["message"] == "warn-selected violation"
                    && event.payload["details"]["downgraded"] == json!(true)
            })
            .collect();
        assert_eq!(
            downgraded_events.len(),
            1,
            "WARN-downgraded violation must still emit exactly one analytics event for THIS test's \
             unique marker (details.downgraded + message); other concurrent invariant_violation \
             events in the shared ring are tolerated"
        );
        let downgraded_event = downgraded_events[0];
        assert_eq!(
            downgraded_event.payload["invariant"],
            "last_offset_monotonic"
        );
        assert_eq!(downgraded_event.provider.as_deref(), Some("codex"));
        assert_eq!(downgraded_event.channel_id, Some(7));
    }

    #[test]
    fn invariant_severity_routes_to_exact_log_level_and_suffix_4422() {
        super::test_support::invariant_severity_routes_to_exact_log_level_and_suffix_4422();
    }
}
