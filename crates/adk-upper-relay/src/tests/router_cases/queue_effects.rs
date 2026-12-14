mod channel_queued_placeholder_pure_tests {
    use agentdesk::router_test_support::intake_gate::queue_effects::{
        MessageId, pick_channel_queued_placeholder,
    };
    use std::collections::HashSet;

    fn ids(items: &[MessageId]) -> HashSet<MessageId> {
        items.iter().copied().collect()
    }

    #[test]
    fn three_queued_messages_collapse_to_one_card() {
        let m1 = MessageId::new(900_000_000_000_070);
        let m2 = MessageId::new(900_000_000_000_071);
        let m3 = MessageId::new(900_000_000_000_072);
        let card = MessageId::new(710_000_000_000_070);

        let picked_2 = pick_channel_queued_placeholder(&[(m1, card)], m2, &ids(&[m1, m2]));
        assert_eq!(picked_2, Some((m1, card)), "m2 coalesces onto m1's card");

        let picked_3 = pick_channel_queued_placeholder(&[(m2, card)], m3, &ids(&[m1, m2, m3]));
        assert_eq!(picked_3, Some((m2, card)), "m3 coalesces onto the one card");
    }
}

mod merged_placeholder_reuse_pure_tests {
    use agentdesk::router_test_support::intake_gate::queue_effects::{
        MessageId, pick_reusable_merged_placeholder,
    };
    use std::collections::HashMap;

    #[test]
    fn second_merged_followup_reuses_rekeyed_card() {
        let a = MessageId::new(800_000_000_000_001);
        let b = MessageId::new(800_000_000_000_002);
        let c = MessageId::new(800_000_000_000_003);
        let card = MessageId::new(700_000_000_000_001);
        let map: HashMap<MessageId, MessageId> = [(b, card)].into_iter().collect();

        let picked = pick_reusable_merged_placeholder(&[a, b, c], c, |id| map.get(&id).copied());

        assert_eq!(picked, Some((b, card)));
    }
}

mod schedule_post_enqueue_idle_drain_tests {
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
}
