use agentdesk::router_test_support::intake_gate::queue_effects::{
    MessageId, pick_channel_queued_placeholder,
};
use std::collections::HashSet;

fn ids(items: &[MessageId]) -> HashSet<MessageId> {
    items.iter().copied().collect()
}

#[test]
fn three_queued_messages_collapse_to_one_card() {
    // Acceptance: queueing 3 messages leaves exactly one visible card.
    // m1 posts CA. m2 reuses CA (re-keyed to m2). m3 reuses it again.
    let m1 = MessageId::new(900_000_000_000_070);
    let m2 = MessageId::new(900_000_000_000_071);
    let m3 = MessageId::new(900_000_000_000_072);
    let card = MessageId::new(710_000_000_000_070);

    // m2: only m1 owns the card.
    let picked_2 = pick_channel_queued_placeholder(&[(m1, card)], m2, &ids(&[m1, m2]));
    assert_eq!(picked_2, Some((m1, card)), "m2 coalesces onto m1's card");

    // After re-key, the card is owned by m2; m3 coalesces onto it.
    let picked_3 = pick_channel_queued_placeholder(&[(m2, card)], m3, &ids(&[m1, m2, m3]));
    assert_eq!(picked_3, Some((m2, card)), "m3 coalesces onto the one card");
}
