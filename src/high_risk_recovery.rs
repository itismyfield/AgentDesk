use crate::services::observability;
#[test]
fn cross_channel_tmux_claim_observability_distinguishes_thread_follow_up_4984() {
    let _guard = observability::test_runtime_lock();
    observability::reset_for_tests();
    let parent_channel_id = poise::serenity_prelude::ChannelId::new(4_984_001);
    let thread_channel_id = poise::serenity_prelude::ChannelId::new(4_984_002);
    let unrelated_channel_id = poise::serenity_prelude::ChannelId::new(4_984_003);

    crate::services::discord::claim_cross_channel_tmux_watcher_for_high_risk_test(
        unrelated_channel_id,
        parent_channel_id,
        None,
    );
    crate::services::discord::claim_cross_channel_tmux_watcher_for_high_risk_test(
        thread_channel_id,
        parent_channel_id,
        Some(parent_channel_id),
    );

    let cross_channel_events: Vec<_> = observability::events::recent(20)
        .into_iter()
        .filter(|event| {
            event.event_type == "invariant_violation"
                && event.payload["invariant"] == "watcher_cross_channel_tmux_claim_observed"
        })
        .collect();
    assert_eq!(
        cross_channel_events.len(),
        2,
        "both intended and unintended cross-channel tmux claims must persist classifications"
    );
    let unintended = cross_channel_events
        .iter()
        .find(|event| {
            event.payload["details"]["claim_classification"] == "unintended_cross_channel_claim"
        })
        .expect("unintended cross-channel claim event");
    assert_eq!(unintended.channel_id, Some(unrelated_channel_id.get()));
    assert_eq!(unintended.provider.as_deref(), Some("claude"));
    assert_eq!(
        unintended.payload["details"]["requested_channel_id"],
        unrelated_channel_id.get()
    );
    assert_eq!(
        unintended.payload["details"]["existing_channel_id"],
        parent_channel_id.get()
    );
    assert_eq!(
        unintended.payload["details"]["tmux_session_name"],
        "AgentDesk-claude-4984-cross-channel-claim"
    );
    assert_eq!(
        unintended.payload["details"]["intention_basis"],
        "existing owner does not match the requesting thread parent"
    );
    assert!(unintended.payload["details"]["thread_parent_channel_id"].is_null());
    assert_eq!(
        unintended.payload["details"]["thread_parent_provenance"],
        "none"
    );

    let intended = cross_channel_events
        .iter()
        .find(|event| {
            event.payload["details"]["claim_classification"] == "intended_thread_follow_up"
        })
        .expect("intended thread follow-up classification event");
    assert_eq!(intended.channel_id, Some(thread_channel_id.get()));
    assert_eq!(
        intended.payload["details"]["thread_parent_channel_id"],
        parent_channel_id.get()
    );
    assert_eq!(
        intended.payload["details"]["thread_parent_provenance"],
        "live_discord"
    );
    assert_eq!(
        intended.payload["details"]["intention_basis"],
        "requesting thread parent matches the existing watcher owner"
    );
}
