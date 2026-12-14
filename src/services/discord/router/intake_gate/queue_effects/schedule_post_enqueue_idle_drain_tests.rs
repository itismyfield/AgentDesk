use agentdesk::router_test_support::intake_gate::queue_effects::should_schedule_post_enqueue_idle_drain;

#[test]
fn schedules_when_enqueued_and_slot_idle() {
    assert!(should_schedule_post_enqueue_idle_drain(true, false));
}

#[test]
fn skips_when_enqueue_was_refused() {
    assert!(!should_schedule_post_enqueue_idle_drain(false, false));
    assert!(!should_schedule_post_enqueue_idle_drain(false, true));
}
