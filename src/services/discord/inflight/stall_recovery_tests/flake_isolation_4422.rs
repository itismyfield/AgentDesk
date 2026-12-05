//! #4422 deterministic regression for the flaky text-log severity witness.

use super::*;
use crate::services::observability::InvariantSeverity;

#[test]
fn legit_reset_records_monotonic_violation_at_typed_warn_4422() {
    let _serialized = monotonic_3358_test_mutex()
        .lock()
        .unwrap_or_else(|error| error.into_inner());

    // The full reset uses its own diagnostic and still trips the debug assertion.
    {
        let temp = TempDir::new().unwrap();
        let channel_id = 44_220_101;
        let mut reset = seed_watcher_stream_state(
            temp.path(),
            channel_id,
            "AgentDesk-claude-4422-reset",
            "streamed answer body",
            120,
        );
        reset.full_response = String::new();
        reset.response_sent_offset = 0;
        let path = inflight_state_path(temp.path(), &ProviderKind::Claude, channel_id);

        let (tripwire, events) = super::super::invariant_test_capture::capture(|| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                validate_inflight_state_for_save(
                    temp.path(),
                    &path,
                    &reset,
                    "src/services/discord/inflight.rs:test",
                )
            }))
        });
        if cfg!(debug_assertions) {
            assert!(tripwire.is_err(), "the monotonic assertion must still fire");
        } else {
            assert!(tripwire.unwrap(), "the reset must still be permitted");
        }

        let diagnostics: Vec<_> = events
            .iter()
            .filter(|event| event.invariant == "response_sent_offset_monotonic")
            .map(|event| (event.severity, event.message))
            .collect();
        assert_eq!(
            diagnostics,
            [(
                InvariantSeverity::Debug,
                "Reset legacy inflight body and offset"
            )],
        );
    }

    // The guard skips stale progress and records the skipped write at DEBUG.
    let temp = TempDir::new().unwrap();
    let channel_id = 44_220_199;
    let mut regression = seed_watcher_stream_state(
        temp.path(),
        channel_id,
        "AgentDesk-claude-4422-stale",
        "the full committed answer",
        200,
    );
    regression.full_response = "stale".to_string();
    regression.response_sent_offset = 3;
    let path = inflight_state_path(temp.path(), &ProviderKind::Claude, channel_id);

    let (tripwire, events) = super::super::invariant_test_capture::capture(|| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            validate_inflight_state_for_save(
                temp.path(),
                &path,
                &regression,
                "src/services/discord/inflight.rs:test",
            )
        }))
    });
    assert!(!tripwire.expect("stale progress must skip without tripping the assertion"));
    let diagnostics: Vec<_> = events
        .iter()
        .filter(|event| event.invariant == "response_sent_offset_monotonic")
        .map(|event| (event.severity, event.message))
        .collect();
    assert_eq!(
        diagnostics,
        [(
            InvariantSeverity::Debug,
            "Skipped stale inflight offset write"
        )],
    );
}
