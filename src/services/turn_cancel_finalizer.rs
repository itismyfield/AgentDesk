use chrono::{DateTime, Utc};
use poise::serenity_prelude::ChannelId;

use crate::services::observability::turn_lifecycle::TurnCancellationDetails;
use crate::services::provider::ProviderKind;
use crate::services::turn_lifecycle::TurnLifecycleStopResult;

pub(crate) const CANCELLED_TURN_STATUS: &str = "cancelled";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnCancelCorrelation {
    pub provider: Option<ProviderKind>,
    pub channel_id: Option<ChannelId>,
    pub dispatch_id: Option<String>,
    pub session_key: Option<String>,
    pub turn_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct FinalizeTurnCancelRequest {
    pub correlation: TurnCancelCorrelation,
    pub reason: String,
    pub surface: String,
    pub lifecycle_path: String,
    pub tmux_killed: bool,
    pub inflight_cleared: bool,
    pub queue_depth: Option<usize>,
    pub queue_preserved: Option<bool>,
    pub termination_recorded: bool,
    pub completed_at: DateTime<Utc>,
}

impl FinalizeTurnCancelRequest {
    pub(crate) fn from_lifecycle_result(
        correlation: TurnCancelCorrelation,
        reason: impl Into<String>,
        surface: impl Into<String>,
        result: &TurnLifecycleStopResult,
    ) -> Self {
        Self {
            correlation,
            reason: reason.into(),
            surface: surface.into(),
            lifecycle_path: result.lifecycle_path.to_string(),
            tmux_killed: result.tmux_killed,
            inflight_cleared: result.inflight_cleared,
            queue_depth: result.queue_depth,
            queue_preserved: result.queue_preserved,
            termination_recorded: result.termination_recorded,
            completed_at: Utc::now(),
        }
    }

    pub fn from_text_stop(
        provider: ProviderKind,
        channel_id: ChannelId,
        command: &str,
        termination_recorded: bool,
    ) -> Self {
        Self {
            correlation: TurnCancelCorrelation {
                provider: Some(provider),
                channel_id: Some(channel_id),
                dispatch_id: None,
                session_key: None,
                turn_id: None,
            },
            reason: command.to_string(),
            surface: text_stop_surface(command).to_string(),
            lifecycle_path: "turn_bridge.stop_active_turn".to_string(),
            tmux_killed: false,
            inflight_cleared: false,
            queue_depth: None,
            queue_preserved: None,
            termination_recorded,
            completed_at: Utc::now(),
        }
    }
}

fn text_stop_surface(command: &str) -> &'static str {
    if command.trim().eq_ignore_ascii_case("!cc stop")
        || command.trim().eq_ignore_ascii_case("!skill stop")
    {
        "text_cc_stop"
    } else {
        "text_stop"
    }
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct FinalizedTurnCancel {
    pub status: &'static str,
    pub completed_at: DateTime<Utc>,
    pub details: TurnCancellationDetails,
    pub correlation: TurnCancelCorrelation,
}

pub fn finalize_turn_cancel(request: FinalizeTurnCancelRequest) -> FinalizedTurnCancel {
    let details = TurnCancellationDetails::new_with_no_op(
        &request.reason,
        &request.surface,
        &request.lifecycle_path,
        request.tmux_killed,
        request.inflight_cleared,
        request.queue_depth,
        request.queue_preserved,
        request.termination_recorded,
        is_no_op_cancel_attempt(&request),
    );

    crate::services::observability::emit_turn_cancelled(
        request
            .correlation
            .provider
            .as_ref()
            .map(ProviderKind::as_str),
        request
            .correlation
            .channel_id
            .map(|channel_id| channel_id.get()),
        request.correlation.dispatch_id.as_deref(),
        request.correlation.session_key.as_deref(),
        request.correlation.turn_id.as_deref(),
        details.clone(),
    );

    FinalizedTurnCancel {
        status: CANCELLED_TURN_STATUS,
        completed_at: request.completed_at,
        details,
        correlation: request.correlation,
    }
}

fn is_no_op_cancel_attempt(request: &FinalizeTurnCancelRequest) -> bool {
    request.lifecycle_path == "direct-fallback"
        && !request.tmux_killed
        && !request.inflight_cleared
        && request.queue_depth.is_none()
        && !request.termination_recorded
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    impl FinalizeTurnCancelRequest {
        fn with_completed_at(mut self, completed_at: DateTime<Utc>) -> Self {
            self.completed_at = completed_at;
            self
        }
    }

    #[tokio::test]
    async fn finalizer_builds_canonical_cancel_record_and_event() {
        let _ = crate::services::observability::events::test_capture::capture_async(
            finalizer_builds_canonical_cancel_record_and_event_scenario(),
        )
        .await;
    }

    async fn finalizer_builds_canonical_cancel_record_and_event_scenario() {
        let _guard = crate::services::observability::test_runtime_lock();
        crate::services::observability::reset_for_tests();
        crate::services::observability::init_observability(None);

        let lifecycle = TurnLifecycleStopResult {
            lifecycle_path: "mailbox_canonical",
            tmux_killed: false,
            inflight_cleared: true,
            queue_depth: Some(3),
            queue_preserved: Some(true),
            termination_recorded: true,
            tmux_session_observed: None,
            queue_depth_before: Some(3),
            queue_depth_after: Some(3),
            queue_disk_present_before: Some(false),
            queue_disk_present_after: Some(false),
            mailbox_foreground_free: Some(true),
            queue_dropped_message_ids: Vec::new(),
        };
        let completed_at = Utc.with_ymd_and_hms(2026, 5, 3, 9, 30, 0).unwrap();
        let result = finalize_turn_cancel(
            FinalizeTurnCancelRequest::from_lifecycle_result(
                TurnCancelCorrelation {
                    provider: Some(ProviderKind::Codex),
                    channel_id: Some(ChannelId::new(1900000000000847601)),
                    dispatch_id: Some("dispatch-1633".to_string()),
                    session_key: Some("codex/session".to_string()),
                    turn_id: Some("turn-1633".to_string()),
                },
                " operator stop ",
                " text_stop ",
                &lifecycle,
            )
            .with_completed_at(completed_at),
        );

        assert_eq!(result.status, CANCELLED_TURN_STATUS);
        assert_eq!(result.completed_at, completed_at);
        assert_eq!(result.details.reason, "operator stop");
        assert_eq!(result.details.surface, "text_stop");
        assert_eq!(result.details.lifecycle_path, "mailbox_canonical");
        assert_eq!(result.details.queue_depth, Some(3));
        assert_eq!(
            result.correlation.dispatch_id.as_deref(),
            Some("dispatch-1633")
        );

        let event = crate::services::observability::events::test_capture::one("turn_cancelled");
        assert!(
            event.channel_id == Some(1900000000000847601),
            "turn_cancelled event must retain the request channel ID"
        );
        assert_eq!(event.provider.as_deref(), Some("codex"));
        assert_eq!(event.payload["reason"], "operator stop");
        assert_eq!(event.payload["surface"], "text_stop");
        assert_eq!(event.payload["lifecyclePath"], "mailbox_canonical");
        assert_eq!(event.payload["inflightCleared"], true);
        assert_eq!(event.payload["queueDepth"], 3);
        assert_eq!(event.payload["queuePreserved"], true);
        assert_eq!(event.payload["terminationRecorded"], true);
        assert_eq!(event.payload["dispatch_id"], "dispatch-1633");
        assert_eq!(event.payload["session_key"], "codex/session");
        assert_eq!(event.payload["turn_id"], "turn-1633");
    }

    #[tokio::test]
    async fn text_stop_finalizer_uses_stable_surface_labels() {
        let _guard = crate::services::observability::test_runtime_lock();
        crate::services::observability::reset_for_tests();
        crate::services::observability::init_observability(None);

        let stop = finalize_turn_cancel(FinalizeTurnCancelRequest::from_text_stop(
            ProviderKind::Claude,
            ChannelId::new(42),
            "!stop",
            true,
        ));
        let cc_stop = finalize_turn_cancel(FinalizeTurnCancelRequest::from_text_stop(
            ProviderKind::Claude,
            ChannelId::new(42),
            "!cc stop",
            false,
        ));
        let skill_stop = finalize_turn_cancel(FinalizeTurnCancelRequest::from_text_stop(
            ProviderKind::Claude,
            ChannelId::new(42),
            "!skill stop",
            false,
        ));

        assert_eq!(stop.status, CANCELLED_TURN_STATUS);
        assert_eq!(stop.details.surface, "text_stop");
        assert_eq!(stop.details.lifecycle_path, "turn_bridge.stop_active_turn");
        assert!(stop.details.termination_recorded);
        assert_eq!(cc_stop.details.surface, "text_cc_stop");
        assert!(!cc_stop.details.termination_recorded);
        assert_eq!(skill_stop.details.surface, "text_cc_stop");
        assert!(!skill_stop.details.termination_recorded);
    }

    #[tokio::test]
    async fn finalizer_marks_session_key_noop_direct_fallback_cancel_attempt() {
        let _ = crate::services::observability::events::test_capture::capture_async(
            finalizer_marks_session_key_noop_direct_fallback_cancel_attempt_scenario(),
        )
        .await;
    }

    async fn finalizer_marks_session_key_noop_direct_fallback_cancel_attempt_scenario() {
        let _guard = crate::services::observability::test_runtime_lock();
        crate::services::observability::reset_for_tests();
        crate::services::observability::init_observability(None);

        let lifecycle = TurnLifecycleStopResult {
            lifecycle_path: "direct-fallback",
            tmux_killed: false,
            inflight_cleared: false,
            queue_depth: None,
            queue_preserved: Some(true),
            termination_recorded: false,
            tmux_session_observed: Some("malformed-session-key".to_string()),
            queue_depth_before: None,
            queue_depth_after: None,
            queue_disk_present_before: Some(false),
            queue_disk_present_after: Some(false),
            mailbox_foreground_free: Some(true),
            queue_dropped_message_ids: Vec::new(),
        };

        let finalized = finalize_turn_cancel(FinalizeTurnCancelRequest::from_lifecycle_result(
            TurnCancelCorrelation {
                provider: Some(ProviderKind::Codex),
                channel_id: None,
                dispatch_id: None,
                session_key: Some("malformed-session-key".to_string()),
                turn_id: None,
            },
            "queue-api cancel_turn (preserve)",
            "queue_cancel_preserve",
            &lifecycle,
        ));

        assert!(finalized.details.emitted_no_op);
        assert_eq!(
            finalized.correlation.session_key.as_deref(),
            Some("malformed-session-key")
        );

        let event = crate::services::observability::events::test_capture::one("turn_cancelled");
        assert_eq!(event.channel_id, None);
        assert_eq!(event.provider.as_deref(), Some("codex"));
        assert_eq!(event.payload["lifecyclePath"], "direct-fallback");
        assert_eq!(event.payload["emittedNoOp"], true);
        assert_eq!(event.payload["session_key"], "malformed-session-key");
        assert!(event.payload["dispatch_id"].is_null());
    }

    #[tokio::test]
    async fn cancel_surface_payload_matrix_preserves_surface_specific_contract() {
        let _ = crate::services::observability::events::test_capture::capture_async(
            cancel_surface_payload_matrix_preserves_surface_specific_contract_scenario(),
        )
        .await;
    }

    async fn cancel_surface_payload_matrix_preserves_surface_specific_contract_scenario() {
        let _guard = crate::services::observability::test_runtime_lock();
        crate::services::observability::reset_for_tests();
        crate::services::observability::init_observability(None);

        let completed_at = Utc.with_ymd_and_hms(2026, 5, 3, 10, 0, 0).unwrap();
        let preserve_lifecycle = TurnLifecycleStopResult {
            lifecycle_path: "mailbox_canonical",
            tmux_killed: false,
            inflight_cleared: false,
            queue_depth: Some(1),
            queue_preserved: Some(true),
            termination_recorded: true,
            tmux_session_observed: None,
            queue_depth_before: Some(1),
            queue_depth_after: Some(1),
            queue_disk_present_before: Some(false),
            queue_disk_present_after: Some(false),
            mailbox_foreground_free: Some(true),
            queue_dropped_message_ids: Vec::new(),
        };
        let channel_id = ChannelId::new(1900000000000847601);
        let cases = vec![
            (
                "!stop",
                "text_stop",
                true,
                None,
                None,
                None,
                FinalizeTurnCancelRequest::from_text_stop(
                    ProviderKind::Codex,
                    channel_id,
                    "!stop",
                    true,
                )
                .with_completed_at(completed_at),
            ),
            (
                "!cc stop",
                "text_cc_stop",
                false,
                None,
                None,
                None,
                FinalizeTurnCancelRequest::from_text_stop(
                    ProviderKind::Codex,
                    channel_id,
                    "!cc stop",
                    false,
                )
                .with_completed_at(completed_at),
            ),
            (
                "queue-api cancel_turn (preserve)",
                "queue_cancel_preserve",
                true,
                Some(1),
                None,
                Some("mac-mini:AgentDesk-codex-adk-cdx"),
                FinalizeTurnCancelRequest::from_lifecycle_result(
                    TurnCancelCorrelation {
                        provider: Some(ProviderKind::Codex),
                        channel_id: Some(channel_id),
                        dispatch_id: None,
                        session_key: Some("mac-mini:AgentDesk-codex-adk-cdx".to_string()),
                        turn_id: None,
                    },
                    "queue-api cancel_turn (preserve)",
                    "queue_cancel_preserve",
                    &preserve_lifecycle,
                )
                .with_completed_at(completed_at),
            ),
            (
                "queue-api cancel_dispatch (preserve)",
                "queue_cancel_preserve",
                true,
                Some(1),
                Some("dispatch-1636"),
                Some("mac-mini:AgentDesk-codex-dispatch-1636"),
                FinalizeTurnCancelRequest::from_lifecycle_result(
                    TurnCancelCorrelation {
                        provider: Some(ProviderKind::Codex),
                        channel_id: Some(channel_id),
                        dispatch_id: Some("dispatch-1636".to_string()),
                        session_key: Some("mac-mini:AgentDesk-codex-dispatch-1636".to_string()),
                        turn_id: None,
                    },
                    "queue-api cancel_dispatch (preserve)",
                    "queue_cancel_preserve",
                    &preserve_lifecycle,
                )
                .with_completed_at(completed_at),
            ),
        ];

        for (
            reason,
            surface,
            expected_termination_recorded,
            expected_queue_depth,
            dispatch_id,
            session_key,
            request,
        ) in cases
        {
            let finalized = finalize_turn_cancel(request);
            assert_eq!(finalized.status, CANCELLED_TURN_STATUS, "{reason}");
            assert_eq!(finalized.completed_at, completed_at, "{reason}");
            assert_eq!(finalized.details.reason, reason, "{reason}");
            assert_eq!(finalized.details.surface, surface, "{reason}");
            assert_eq!(
                finalized.details.queue_depth, expected_queue_depth,
                "{reason}"
            );
            assert_eq!(
                finalized.details.queue_preserved,
                expected_queue_depth.map(|_| true),
                "{reason}"
            );
            assert_eq!(
                finalized.details.termination_recorded, expected_termination_recorded,
                "{reason}"
            );
            assert_eq!(
                finalized.correlation.dispatch_id.as_deref(),
                dispatch_id,
                "{reason}"
            );
            assert_eq!(
                finalized.correlation.session_key.as_deref(),
                session_key,
                "{reason}"
            );
        }

        let events: Vec<_> = crate::services::observability::events::test_capture::snapshot()
            .into_iter()
            .filter(|event| event.event_type == "turn_cancelled")
            .collect();
        assert_eq!(events.len(), 4);

        for expected_reason in [
            "!stop",
            "!cc stop",
            "queue-api cancel_turn (preserve)",
            "queue-api cancel_dispatch (preserve)",
        ] {
            assert!(
                events
                    .iter()
                    .any(|event| event.payload["reason"] == expected_reason),
                "{expected_reason} must emit the canonical turn_cancelled payload"
            );
        }
        let cc_stop_event = events
            .iter()
            .find(|event| event.payload["reason"] == "!cc stop")
            .expect("!cc stop event should be recorded");
        assert_eq!(cc_stop_event.payload["terminationRecorded"], false);
        assert_eq!(
            cc_stop_event.payload.get("queuePreserved"),
            Some(&serde_json::Value::Null)
        );

        for expected_reason in [
            "queue-api cancel_turn (preserve)",
            "queue-api cancel_dispatch (preserve)",
        ] {
            let event = events
                .iter()
                .find(|event| event.payload["reason"] == expected_reason)
                .expect("queue API event should be recorded");
            assert_eq!(event.payload["queueDepth"], 1);
            assert_eq!(event.payload["queuePreserved"], true);
            assert_eq!(event.payload["terminationRecorded"], true);
        }
    }
}
