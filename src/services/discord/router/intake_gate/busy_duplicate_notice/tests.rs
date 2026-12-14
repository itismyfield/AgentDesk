use agentdesk::router_test_support::intake_gate::{
    EnqueueRefusalReason, should_silence_duplicate_notice as should_silence,
};

#[test]
fn silences_already_queued_source_id_duplicate_notice() {
    assert!(should_silence(Some(
        EnqueueRefusalReason::SourceIdAlreadyQueued
    )));
    assert!(should_silence(Some(
        EnqueueRefusalReason::AlreadyActiveTurn
    )));
    assert!(should_silence(Some(
        EnqueueRefusalReason::AbsorbedByActiveTurn
    )));
}
