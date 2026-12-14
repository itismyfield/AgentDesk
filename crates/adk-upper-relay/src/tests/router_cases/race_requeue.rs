use adk_runtime::config::set_agentdesk_root_for_test;
use agentdesk::router_test_support::build_race_requeued_intervention;
use poise::serenity_prelude::{MessageId, UserId};

#[test]
fn race_requeue_carries_the_intake_cancel_preservation_decision() {
    let runtime_root = tempfile::tempdir().expect("race-requeue runtime root");
    let _root_guard = set_agentdesk_root_for_test(runtime_root.path());
    let message_id = MessageId::new(4_247_201);

    let human = build_race_requeued_intervention(
        UserId::new(77),
        message_id,
        "keep this instruction",
        true,
        None,
        false,
        false,
        Vec::new(),
    );
    assert!(human.preserve_on_cancel());
    assert_eq!(human.source_message_queued_generations.len(), 1);
    assert!(human.source_message_queued_generations[0].preserve_on_cancel);

    let automation = build_race_requeued_intervention(
        UserId::new(78),
        MessageId::new(4_247_202),
        "DISPATCH:automation",
        false,
        None,
        false,
        false,
        Vec::new(),
    );
    assert!(!automation.preserve_on_cancel());
    assert!(!automation.source_message_queued_generations[0].preserve_on_cancel);
}
